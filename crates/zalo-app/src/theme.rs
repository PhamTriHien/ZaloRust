use std::sync::Mutex;
use std::sync::atomic::{AtomicU32, Ordering};
use std::time::{Duration, Instant};

use egui::{
    Color32, CornerRadius, CursorIcon, FontFamily, FontId, Margin, RichText, Shadow, Stroke,
    TextStyle, Visuals,
};

pub const FONT_SEMIBOLD: &str = "semibold";
pub const FONT_BOLD: &str = "bold";
pub const FONT_SCALE_MIN: f32 = 0.80;
pub const FONT_SCALE_MAX: f32 = 1.50;

static CURRENT_FONT_SCALE_BITS: AtomicU32 = AtomicU32::new(1.0_f32.to_bits());

pub fn current_font_scale() -> f32 {
    let raw = f32::from_bits(CURRENT_FONT_SCALE_BITS.load(Ordering::Relaxed));
    if raw.is_finite() {
        raw.clamp(FONT_SCALE_MIN, FONT_SCALE_MAX)
    } else {
        1.0
    }
}

pub fn scaled_size(base: f32) -> f32 {
    if base.is_finite() {
        (base * current_font_scale()).clamp(8.0, 56.0)
    } else {
        14.0
    }
}

pub fn scaled_ui(base: f32) -> f32 {
    if base.is_finite() {
        (base * current_font_scale().clamp(0.85, 1.35))
            .round()
            .max(1.0)
    } else {
        1.0
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ThemeMode {
    Light,
    Dark,
    GlassLight,
    GlassDark,
    System,
}

pub fn is_glass_theme(mode: ThemeMode) -> bool {
    matches!(mode, ThemeMode::GlassLight | ThemeMode::GlassDark)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum AccentPreset {
    #[default]
    ZaloBlue,
    Indigo,
    Teal,
    Violet,
}

#[derive(Debug, Clone, Copy)]
pub struct ZaloPalette {
    pub nav_rail_bg: Color32,
    pub nav_rail_hover: Color32,
    pub nav_rail_active: Color32,
    pub sidebar_bg: Color32,
    pub chat_bg: Color32,
    pub header_bg: Color32,
    pub card_bg: Color32,
    pub hover_bg: Color32,
    pub selected_bg: Color32,
    pub pinned_bg: Color32,
    pub input_bg: Color32,
    pub bubble_self: Color32,
    pub bubble_peer: Color32,
    pub bubble_quote_bg: Color32,
    pub bubble_quote_peer_bg: Color32,
    pub text_primary: Color32,
    pub text_secondary: Color32,
    pub text_muted: Color32,
    pub text_quote: Color32,
    pub accent_blue: Color32,
    pub accent_blue_hover: Color32,
    pub primary_btn_bg: Color32,
    pub border: Color32,
    pub control_border: Color32,
    pub divider: Color32,
    pub online_green: Color32,
    pub online_text: Color32,
    pub unread_red: Color32,
    pub unread_badge_bg: Color32,
    pub muted_badge_bg: Color32,
    pub pin_amber: Color32,
    pub danger_red: Color32,
    pub danger_btn_bg: Color32,
    pub danger_banner_bg: Color32,
    pub pin_banner_bg: Color32,
    pub reminder_accent: Color32,
    pub important_red: Color32,
    pub selected_tint: Color32,
    pub hidden_lock_accent: Color32,
    pub recording_red: Color32,
    pub timestamp_pill_bg: Color32,
    pub timestamp_seen_text: Color32,
    pub reaction_bg: Color32,
    pub scrim_bg: Color32,
    pub toast_bg: Color32,
}

pub const LIGHT_PALETTE: ZaloPalette = ZaloPalette {
    nav_rail_bg: Color32::from_rgb(0x00, 0x5A, 0xE0),
    nav_rail_hover: Color32::from_rgb(0x00, 0x4C, 0xC0),
    nav_rail_active: Color32::from_rgb(0x00, 0x42, 0xA6),
    sidebar_bg: Color32::from_rgb(0xFF, 0xFF, 0xFF),
    chat_bg: Color32::from_rgb(0xEB, 0xEC, 0xF0),
    header_bg: Color32::from_rgb(0xFF, 0xFF, 0xFF),
    card_bg: Color32::from_rgb(0xFF, 0xFF, 0xFF),
    hover_bg: Color32::from_rgb(0xF1, 0xF2, 0xF4),
    selected_bg: Color32::from_rgb(0xE5, 0xF1, 0xFF),
    pinned_bg: Color32::from_rgb(0xF7, 0xF8, 0xFA),
    input_bg: Color32::from_rgb(0xF1, 0xF2, 0xF4),
    bubble_self: Color32::from_rgb(0xE5, 0xF1, 0xFF),
    bubble_peer: Color32::from_rgb(0xFF, 0xFF, 0xFF),
    bubble_quote_bg: Color32::from_rgb(0xD6, 0xE7, 0xFF),
    bubble_quote_peer_bg: Color32::from_rgb(0xF1, 0xF2, 0xF4),
    text_primary: Color32::from_rgb(0x08, 0x1B, 0x3A),
    text_secondary: Color32::from_rgb(0x5A, 0x69, 0x81),
    text_muted: Color32::from_rgb(0x59, 0x67, 0x7D),
    text_quote: Color32::from_rgb(0x44, 0x54, 0x6F),
    accent_blue: Color32::from_rgb(0x00, 0x5A, 0xE0),
    accent_blue_hover: Color32::from_rgb(0x00, 0x4C, 0xC0),
    primary_btn_bg: Color32::from_rgb(0x00, 0x68, 0xFF),
    border: Color32::from_rgb(0xD6, 0xDB, 0xE1),
    control_border: Color32::from_rgb(0x94, 0xA3, 0xB8),
    divider: Color32::from_rgb(0xE5, 0xE7, 0xEB),
    online_green: Color32::from_rgb(0x37, 0xB3, 0x61),
    online_text: Color32::from_rgb(0x15, 0x80, 0x3D),
    unread_red: Color32::from_rgb(0xC3, 0x18, 0x18),
    unread_badge_bg: Color32::from_rgb(0xC3, 0x18, 0x18),
    muted_badge_bg: Color32::from_rgb(0x59, 0x67, 0x7D),
    pin_amber: Color32::from_rgb(0xB4, 0x53, 0x09),
    danger_red: Color32::from_rgb(0xC3, 0x18, 0x18),
    danger_btn_bg: Color32::from_rgb(0xC3, 0x18, 0x18),
    danger_banner_bg: Color32::from_rgb(0xFE, 0xE2, 0xE2),
    pin_banner_bg: Color32::from_rgb(0xFE, 0xF7, 0xE6),
    reminder_accent: Color32::from_rgb(0x4F, 0x46, 0xE5),
    important_red: Color32::from_rgb(0xC8, 0x1E, 0x1E),
    selected_tint: Color32::from_rgba_unmultiplied_const(0x00, 0x5A, 0xE0, 28),
    hidden_lock_accent: Color32::from_rgb(0x0F, 0x76, 0x6E),
    recording_red: Color32::from_rgb(0xD3, 0x20, 0x20),
    timestamp_pill_bg: Color32::from_rgba_unmultiplied_const(0, 0, 0, 150),
    timestamp_seen_text: Color32::from_rgb(0xBA, 0xE6, 0xFD),
    reaction_bg: Color32::from_rgb(0xFF, 0xFF, 0xFF),
    scrim_bg: Color32::from_black_alpha(115),
    toast_bg: Color32::from_rgb(0x1E, 0x29, 0x3B),
};

pub const DARK_PALETTE: ZaloPalette = ZaloPalette {
    nav_rail_bg: Color32::from_rgb(0x12, 0x14, 0x16),
    nav_rail_hover: Color32::from_rgb(0x24, 0x28, 0x2E),
    nav_rail_active: Color32::from_rgb(0x1D, 0x20, 0x25),
    sidebar_bg: Color32::from_rgb(0x22, 0x26, 0x2B),
    chat_bg: Color32::from_rgb(0x16, 0x19, 0x1D),
    header_bg: Color32::from_rgb(0x22, 0x26, 0x2B),
    card_bg: Color32::from_rgb(0x22, 0x26, 0x2B),
    hover_bg: Color32::from_rgb(0x2C, 0x31, 0x38),
    selected_bg: Color32::from_rgb(0x1F, 0x34, 0x4D),
    pinned_bg: Color32::from_rgb(0x1D, 0x20, 0x25),
    input_bg: Color32::from_rgb(0x16, 0x19, 0x1D),
    bubble_self: Color32::from_rgb(0x1F, 0x34, 0x4D),
    bubble_peer: Color32::from_rgb(0x28, 0x2D, 0x33),
    bubble_quote_bg: Color32::from_rgb(0x16, 0x25, 0x38),
    bubble_quote_peer_bg: Color32::from_rgb(0x22, 0x26, 0x2B),
    text_primary: Color32::from_rgb(0xDF, 0xE2, 0xE7),
    text_secondary: Color32::from_rgb(0x9F, 0xAC, 0xBC),
    text_muted: Color32::from_rgb(0x95, 0xA3, 0xB5),
    text_quote: Color32::from_rgb(0xD4, 0xD7, 0xDE),
    accent_blue: Color32::from_rgb(0x4D, 0xA3, 0xFF),
    accent_blue_hover: Color32::from_rgb(0x33, 0x84, 0xFF),
    primary_btn_bg: Color32::from_rgb(0x00, 0x68, 0xFF),
    border: Color32::from_rgb(0x36, 0x3C, 0x45),
    control_border: Color32::from_rgb(0x52, 0x5B, 0x68),
    divider: Color32::from_rgb(0x2E, 0x34, 0x3D),
    online_green: Color32::from_rgb(0x37, 0xB3, 0x61),
    online_text: Color32::from_rgb(0x4A, 0xDE, 0x80),
    unread_red: Color32::from_rgb(0xF8, 0x71, 0x71),
    unread_badge_bg: Color32::from_rgb(0xC8, 0x1E, 0x1E),
    muted_badge_bg: Color32::from_rgb(0x4B, 0x55, 0x63),
    pin_amber: Color32::from_rgb(0xF5, 0x9E, 0x0B),
    danger_red: Color32::from_rgb(0xF8, 0x71, 0x71),
    danger_btn_bg: Color32::from_rgb(0xC8, 0x1E, 0x1E),
    danger_banner_bg: Color32::from_rgb(0x3B, 0x18, 0x1C),
    pin_banner_bg: Color32::from_rgb(0x2A, 0x26, 0x1D),
    reminder_accent: Color32::from_rgb(0xA5, 0x99, 0xFF),
    important_red: Color32::from_rgb(0xF8, 0x71, 0x71),
    selected_tint: Color32::from_rgba_unmultiplied_const(0x4D, 0xA3, 0xFF, 38),
    hidden_lock_accent: Color32::from_rgb(0x2D, 0xD4, 0xBF),
    recording_red: Color32::from_rgb(0xF8, 0x71, 0x71),
    timestamp_pill_bg: Color32::from_rgba_unmultiplied_const(15, 23, 42, 185),
    timestamp_seen_text: Color32::from_rgb(0xBA, 0xE6, 0xFD),
    reaction_bg: Color32::from_rgb(0x28, 0x2D, 0x33),
    scrim_bg: Color32::from_black_alpha(165),
    toast_bg: Color32::from_rgb(0x33, 0x41, 0x55),
};

pub const GLASS_LIGHT_PALETTE: ZaloPalette = ZaloPalette {
    nav_rail_bg: Color32::from_rgba_unmultiplied_const(0x00, 0x42, 0xAD, 196),
    nav_rail_hover: Color32::from_rgba_unmultiplied_const(0x00, 0x38, 0x99, 212),
    nav_rail_active: Color32::from_rgba_unmultiplied_const(0x00, 0x30, 0x85, 224),
    sidebar_bg: Color32::from_rgba_unmultiplied_const(0xF6, 0xF9, 0xFF, 176),
    chat_bg: Color32::from_rgba_unmultiplied_const(0xEA, 0xF0, 0xF8, 128),
    header_bg: Color32::from_rgba_unmultiplied_const(0xFA, 0xFC, 0xFF, 192),
    card_bg: Color32::from_rgba_unmultiplied_const(0xFC, 0xFD, 0xFF, 236),
    hover_bg: Color32::from_rgba_unmultiplied_const(0xEC, 0xF2, 0xFA, 185),
    selected_bg: Color32::from_rgba_unmultiplied_const(0xDA, 0xEB, 0xFF, 210),
    pinned_bg: Color32::from_rgba_unmultiplied_const(0xF2, 0xF6, 0xFC, 188),
    input_bg: Color32::from_rgba_unmultiplied_const(0xF4, 0xF7, 0xFC, 185),
    bubble_self: Color32::from_rgba_unmultiplied_const(0xDA, 0xEB, 0xFF, 214),
    bubble_peer: Color32::from_rgba_unmultiplied_const(0xFF, 0xFF, 0xFF, 226),
    bubble_quote_bg: Color32::from_rgba_unmultiplied_const(0xC6, 0xDE, 0xFF, 216),
    bubble_quote_peer_bg: Color32::from_rgba_unmultiplied_const(0xEA, 0xF0, 0xF8, 214),
    text_primary: Color32::from_rgb(0x08, 0x1B, 0x3A),
    text_secondary: Color32::from_rgb(0x43, 0x51, 0x68),
    text_muted: Color32::from_rgb(0x4D, 0x5B, 0x72),
    text_quote: Color32::from_rgb(0x37, 0x47, 0x62),
    accent_blue: Color32::from_rgb(0x00, 0x52, 0xCC),
    accent_blue_hover: Color32::from_rgb(0x00, 0x42, 0xA8),
    primary_btn_bg: Color32::from_rgb(0x00, 0x64, 0xF5),
    border: Color32::from_rgba_unmultiplied_const(0xC2, 0xD2, 0xE6, 170),
    control_border: Color32::from_rgba_unmultiplied_const(0x74, 0x88, 0xA3, 195),
    divider: Color32::from_rgba_unmultiplied_const(0xCB, 0xD8, 0xEA, 140),
    online_green: Color32::from_rgb(0x37, 0xB3, 0x61),
    online_text: Color32::from_rgb(0x13, 0x72, 0x36),
    unread_red: Color32::from_rgb(0xC3, 0x18, 0x18),
    unread_badge_bg: Color32::from_rgb(0xC3, 0x18, 0x18),
    muted_badge_bg: Color32::from_rgb(0x52, 0x60, 0x76),
    pin_amber: Color32::from_rgb(0x9A, 0x45, 0x06),
    danger_red: Color32::from_rgb(0xB9, 0x16, 0x16),
    danger_btn_bg: Color32::from_rgb(0xC3, 0x18, 0x18),
    danger_banner_bg: Color32::from_rgba_unmultiplied_const(0xFE, 0xE2, 0xE2, 218),
    pin_banner_bg: Color32::from_rgba_unmultiplied_const(0xFE, 0xF7, 0xE6, 220),
    reminder_accent: Color32::from_rgb(0x43, 0x38, 0xCA),
    important_red: Color32::from_rgb(0xB9, 0x16, 0x16),
    selected_tint: Color32::from_rgba_unmultiplied_const(0x00, 0x52, 0xCC, 34),
    hidden_lock_accent: Color32::from_rgb(0x0D, 0x68, 0x61),
    recording_red: Color32::from_rgb(0xB9, 0x16, 0x16),
    timestamp_pill_bg: Color32::from_rgba_unmultiplied_const(15, 23, 42, 180),
    timestamp_seen_text: Color32::from_rgb(0xBA, 0xE6, 0xFD),
    reaction_bg: Color32::from_rgba_unmultiplied_const(0xFF, 0xFF, 0xFF, 232),
    scrim_bg: Color32::from_black_alpha(105),
    toast_bg: Color32::from_rgba_unmultiplied_const(0x18, 0x23, 0x34, 236),
};

pub const GLASS_DARK_PALETTE: ZaloPalette = ZaloPalette {
    nav_rail_bg: Color32::from_rgba_unmultiplied_const(0x0E, 0x13, 0x1B, 198),
    nav_rail_hover: Color32::from_rgba_unmultiplied_const(0x1E, 0x26, 0x33, 214),
    nav_rail_active: Color32::from_rgba_unmultiplied_const(0x19, 0x2D, 0x47, 224),
    sidebar_bg: Color32::from_rgba_unmultiplied_const(0x19, 0x1F, 0x29, 178),
    chat_bg: Color32::from_rgba_unmultiplied_const(0x11, 0x16, 0x1E, 135),
    header_bg: Color32::from_rgba_unmultiplied_const(0x1A, 0x21, 0x2C, 194),
    card_bg: Color32::from_rgba_unmultiplied_const(0x1C, 0x23, 0x2F, 234),
    hover_bg: Color32::from_rgba_unmultiplied_const(0x27, 0x30, 0x3F, 195),
    selected_bg: Color32::from_rgba_unmultiplied_const(0x1D, 0x36, 0x54, 215),
    pinned_bg: Color32::from_rgba_unmultiplied_const(0x17, 0x1E, 0x28, 192),
    input_bg: Color32::from_rgba_unmultiplied_const(0x13, 0x19, 0x22, 176),
    bubble_self: Color32::from_rgba_unmultiplied_const(0x1C, 0x35, 0x52, 214),
    bubble_peer: Color32::from_rgba_unmultiplied_const(0x22, 0x29, 0x36, 218),
    bubble_quote_bg: Color32::from_rgba_unmultiplied_const(0x15, 0x27, 0x3E, 216),
    bubble_quote_peer_bg: Color32::from_rgba_unmultiplied_const(0x1B, 0x22, 0x2E, 214),
    text_primary: Color32::from_rgb(0xED, 0xF2, 0xF7),
    text_secondary: Color32::from_rgb(0xA6, 0xB4, 0xC6),
    text_muted: Color32::from_rgb(0x9C, 0xAA, 0xBD),
    text_quote: Color32::from_rgb(0xD8, 0xDF, 0xE8),
    accent_blue: Color32::from_rgb(0x5E, 0xB2, 0xFF),
    accent_blue_hover: Color32::from_rgb(0x42, 0x99, 0xFF),
    primary_btn_bg: Color32::from_rgb(0x00, 0x68, 0xFF),
    border: Color32::from_rgba_unmultiplied_const(0xFF, 0xFF, 0xFF, 42),
    control_border: Color32::from_rgba_unmultiplied_const(0x94, 0xA8, 0xC4, 88),
    divider: Color32::from_rgba_unmultiplied_const(0xFF, 0xFF, 0xFF, 28),
    online_green: Color32::from_rgb(0x37, 0xB3, 0x61),
    online_text: Color32::from_rgb(0x4A, 0xDE, 0x80),
    unread_red: Color32::from_rgb(0xFA, 0x7A, 0x7A),
    unread_badge_bg: Color32::from_rgb(0xC8, 0x1E, 0x1E),
    muted_badge_bg: Color32::from_rgb(0x47, 0x52, 0x62),
    pin_amber: Color32::from_rgb(0xF6, 0xA6, 0x23),
    danger_red: Color32::from_rgb(0xFA, 0x7A, 0x7A),
    danger_btn_bg: Color32::from_rgb(0xC8, 0x1E, 0x1E),
    danger_banner_bg: Color32::from_rgba_unmultiplied_const(0x3B, 0x17, 0x1C, 216),
    pin_banner_bg: Color32::from_rgba_unmultiplied_const(0x2B, 0x26, 0x1B, 216),
    reminder_accent: Color32::from_rgb(0xAD, 0xA3, 0xFF),
    important_red: Color32::from_rgb(0xFA, 0x7A, 0x7A),
    selected_tint: Color32::from_rgba_unmultiplied_const(0x5E, 0xB2, 0xFF, 42),
    hidden_lock_accent: Color32::from_rgb(0x38, 0xDD, 0xC8),
    recording_red: Color32::from_rgb(0xFA, 0x7A, 0x7A),
    timestamp_pill_bg: Color32::from_rgba_unmultiplied_const(10, 15, 24, 195),
    timestamp_seen_text: Color32::from_rgb(0xBA, 0xE6, 0xFD),
    reaction_bg: Color32::from_rgba_unmultiplied_const(0x25, 0x2D, 0x3B, 232),
    scrim_bg: Color32::from_black_alpha(155),
    toast_bg: Color32::from_rgba_unmultiplied_const(0x28, 0x33, 0x44, 236),
};

pub const HIGH_CONTRAST_LIGHT_PALETTE: ZaloPalette = ZaloPalette {
    nav_rail_bg: Color32::from_rgb(0x00, 0x3D, 0x99),
    nav_rail_hover: Color32::from_rgb(0x00, 0x2E, 0x73),
    nav_rail_active: Color32::from_rgb(0x00, 0x1F, 0x4D),
    sidebar_bg: Color32::from_rgb(0xFF, 0xFF, 0xFF),
    chat_bg: Color32::from_rgb(0xF8, 0xFA, 0xFC),
    header_bg: Color32::from_rgb(0xFF, 0xFF, 0xFF),
    card_bg: Color32::from_rgb(0xFF, 0xFF, 0xFF),
    hover_bg: Color32::from_rgb(0xE2, 0xE8, 0xF0),
    selected_bg: Color32::from_rgb(0xDB, 0xEA, 0xFE),
    pinned_bg: Color32::from_rgb(0xF1, 0xF5, 0xF9),
    input_bg: Color32::from_rgb(0xFF, 0xFF, 0xFF),
    bubble_self: Color32::from_rgb(0xDB, 0xEA, 0xFE),
    bubble_peer: Color32::from_rgb(0xFF, 0xFF, 0xFF),
    bubble_quote_bg: Color32::from_rgb(0xBF, 0xDB, 0xFE),
    bubble_quote_peer_bg: Color32::from_rgb(0xE2, 0xE8, 0xF0),
    text_primary: Color32::from_rgb(0x00, 0x00, 0x00),
    text_secondary: Color32::from_rgb(0x1E, 0x29, 0x3B),
    text_muted: Color32::from_rgb(0x33, 0x41, 0x55),
    text_quote: Color32::from_rgb(0x0F, 0x17, 0x2A),
    accent_blue: Color32::from_rgb(0x00, 0x3D, 0x99),
    accent_blue_hover: Color32::from_rgb(0x00, 0x2E, 0x73),
    primary_btn_bg: Color32::from_rgb(0x00, 0x3D, 0x99),
    border: Color32::from_rgb(0x33, 0x41, 0x55),
    control_border: Color32::from_rgb(0x0F, 0x17, 0x2A),
    divider: Color32::from_rgb(0x47, 0x55, 0x69),
    online_green: Color32::from_rgb(0x15, 0x80, 0x3D),
    online_text: Color32::from_rgb(0x14, 0x53, 0x2D),
    unread_red: Color32::from_rgb(0x99, 0x1B, 0x1B),
    unread_badge_bg: Color32::from_rgb(0x99, 0x1B, 0x1B),
    muted_badge_bg: Color32::from_rgb(0x33, 0x41, 0x55),
    pin_amber: Color32::from_rgb(0x78, 0x35, 0x0F),
    danger_red: Color32::from_rgb(0x99, 0x1B, 0x1B),
    danger_btn_bg: Color32::from_rgb(0x99, 0x1B, 0x1B),
    danger_banner_bg: Color32::from_rgb(0xFE, 0xE2, 0xE2),
    pin_banner_bg: Color32::from_rgb(0xFE, 0xF3, 0xC7),
    reminder_accent: Color32::from_rgb(0x37, 0x30, 0xA3),
    important_red: Color32::from_rgb(0x99, 0x1B, 0x1B),
    selected_tint: Color32::from_rgba_unmultiplied_const(0x00, 0x3D, 0x99, 44),
    hidden_lock_accent: Color32::from_rgb(0x11, 0x5E, 0x59),
    recording_red: Color32::from_rgb(0x99, 0x1B, 0x1B),
    timestamp_pill_bg: Color32::from_rgba_unmultiplied_const(0, 0, 0, 200),
    timestamp_seen_text: Color32::from_rgb(0xBA, 0xE6, 0xFD),
    reaction_bg: Color32::from_rgb(0xFF, 0xFF, 0xFF),
    scrim_bg: Color32::from_black_alpha(145),
    toast_bg: Color32::from_rgb(0x0F, 0x17, 0x2A),
};

pub const HIGH_CONTRAST_DARK_PALETTE: ZaloPalette = ZaloPalette {
    nav_rail_bg: Color32::from_rgb(0x00, 0x00, 0x00),
    nav_rail_hover: Color32::from_rgb(0x1A, 0x1D, 0x24),
    nav_rail_active: Color32::from_rgb(0x00, 0x3B, 0x8E),
    sidebar_bg: Color32::from_rgb(0x00, 0x00, 0x00),
    chat_bg: Color32::from_rgb(0x05, 0x05, 0x05),
    header_bg: Color32::from_rgb(0x00, 0x00, 0x00),
    card_bg: Color32::from_rgb(0x0A, 0x0A, 0x0C),
    hover_bg: Color32::from_rgb(0x18, 0x1A, 0x20),
    selected_bg: Color32::from_rgb(0x00, 0x33, 0x66),
    pinned_bg: Color32::from_rgb(0x10, 0x12, 0x16),
    input_bg: Color32::from_rgb(0x00, 0x00, 0x00),
    bubble_self: Color32::from_rgb(0x00, 0x2B, 0x59),
    bubble_peer: Color32::from_rgb(0x12, 0x14, 0x18),
    bubble_quote_bg: Color32::from_rgb(0x00, 0x1F, 0x40),
    bubble_quote_peer_bg: Color32::from_rgb(0x1A, 0x1D, 0x24),
    text_primary: Color32::from_rgb(0xFF, 0xFF, 0xFF),
    text_secondary: Color32::from_rgb(0xE5, 0xE7, 0xEB),
    text_muted: Color32::from_rgb(0xCB, 0xD5, 0xE1),
    text_quote: Color32::from_rgb(0xF3, 0xF4, 0xF6),
    accent_blue: Color32::from_rgb(0x66, 0xB8, 0xFF),
    accent_blue_hover: Color32::from_rgb(0x8A, 0xCA, 0xFF),
    primary_btn_bg: Color32::from_rgb(0x00, 0x52, 0xCC),
    border: Color32::from_rgb(0xD1, 0xD5, 0xDB),
    control_border: Color32::from_rgb(0xFF, 0xFF, 0xFF),
    divider: Color32::from_rgb(0x9C, 0xA3, 0xAF),
    online_green: Color32::from_rgb(0x22, 0xC5, 0x5E),
    online_text: Color32::from_rgb(0x6E, 0xE7, 0xB7),
    unread_red: Color32::from_rgb(0xFF, 0x80, 0x80),
    unread_badge_bg: Color32::from_rgb(0xB9, 0x1C, 0x1C),
    muted_badge_bg: Color32::from_rgb(0x37, 0x41, 0x51),
    pin_amber: Color32::from_rgb(0xFC, 0xD3, 0x4D),
    danger_red: Color32::from_rgb(0xFF, 0x80, 0x80),
    danger_btn_bg: Color32::from_rgb(0xB9, 0x1C, 0x1C),
    danger_banner_bg: Color32::from_rgb(0x3F, 0x0E, 0x13),
    pin_banner_bg: Color32::from_rgb(0x1F, 0x1A, 0x08),
    reminder_accent: Color32::from_rgb(0xC4, 0xB5, 0xFD),
    important_red: Color32::from_rgb(0xFF, 0x80, 0x80),
    selected_tint: Color32::from_rgba_unmultiplied_const(0x66, 0xB8, 0xFF, 64),
    hidden_lock_accent: Color32::from_rgb(0x5E, 0xEA, 0xD4),
    recording_red: Color32::from_rgb(0xFF, 0x80, 0x80),
    timestamp_pill_bg: Color32::from_rgba_unmultiplied_const(0, 0, 0, 210),
    timestamp_seen_text: Color32::from_rgb(0xBA, 0xE6, 0xFD),
    reaction_bg: Color32::from_rgb(0x12, 0x14, 0x18),
    scrim_bg: Color32::from_black_alpha(190),
    toast_bg: Color32::from_rgb(0x1F, 0x29, 0x37),
};

pub fn high_contrast_palette(dark: bool) -> ZaloPalette {
    if dark {
        HIGH_CONTRAST_DARK_PALETTE
    } else {
        HIGH_CONTRAST_LIGHT_PALETTE
    }
}

const OS_QUERY_CACHE_TTL: Duration = Duration::from_secs(2);

static OS_DARK_MODE_CACHE: Mutex<Option<(Instant, bool)>> = Mutex::new(None);
static OS_HIGH_CONTRAST_CACHE: Mutex<Option<(Instant, bool)>> = Mutex::new(None);
static OS_ANIMATIONS_CACHE: Mutex<Option<(Instant, bool)>> = Mutex::new(None);

fn cached_ttl_bool_at(
    cache: &Mutex<Option<(Instant, bool)>>,
    now: Instant,
    ttl: Duration,
    query: impl FnOnce() -> bool,
) -> bool {
    let mut guard = cache.lock().unwrap_or_else(|e| e.into_inner());
    if let Some((cached_at, value)) = *guard
        && now.saturating_duration_since(cached_at) < ttl
    {
        return value;
    }
    let fresh = query();
    *guard = Some((now, fresh));
    fresh
}

/// Returns whether OS dark mode is active, cached for 2 seconds.
pub fn cached_os_dark_mode() -> bool {
    cached_ttl_bool_at(
        &OS_DARK_MODE_CACHE,
        Instant::now(),
        OS_QUERY_CACHE_TTL,
        crate::platform::is_system_dark_mode,
    )
}

/// Returns whether OS high-contrast mode is active, cached for 2 seconds.
pub fn cached_os_high_contrast() -> bool {
    cached_ttl_bool_at(
        &OS_HIGH_CONTRAST_CACHE,
        Instant::now(),
        OS_QUERY_CACHE_TTL,
        crate::platform::is_windows_high_contrast,
    )
}

/// Returns whether OS client-area animations are enabled, cached for 2 seconds.
pub fn cached_os_animations_enabled() -> bool {
    cached_ttl_bool_at(
        &OS_ANIMATIONS_CACHE,
        Instant::now(),
        OS_QUERY_CACHE_TTL,
        crate::platform::is_os_animations_enabled,
    )
}

pub fn resolve_dark_mode(mode: ThemeMode) -> bool {
    match mode {
        ThemeMode::Light | ThemeMode::GlassLight => false,
        ThemeMode::Dark | ThemeMode::GlassDark => true,
        ThemeMode::System => cached_os_dark_mode(),
    }
}

pub fn palette(mode: ThemeMode) -> ZaloPalette {
    resolve_palette(mode, AccentPreset::ZaloBlue, None)
}

pub fn palette_with_accent(mode: ThemeMode, accent: AccentPreset) -> ZaloPalette {
    resolve_palette(mode, accent, None)
}

struct AccentSpec {
    accent: [u8; 3],
    accent_hover: [u8; 3],
    primary_btn: [u8; 3],
    nav_bg: [u8; 3],
    nav_hover: [u8; 3],
    nav_active: [u8; 3],
    selected_bg: [u8; 3],
    bubble_self: [u8; 3],
    bubble_quote: [u8; 3],
}

fn rgba(rgb: [u8; 3], alpha: u8) -> Color32 {
    Color32::from_rgba_unmultiplied(rgb[0], rgb[1], rgb[2], alpha)
}

fn apply_accent_preset(pal: &mut ZaloPalette, dark: bool, glass: bool, accent: AccentPreset) {
    let spec = match (glass, dark, accent) {
        (_, _, AccentPreset::ZaloBlue) => return,
        (false, false, AccentPreset::Indigo) => AccentSpec {
            accent: [0x43, 0x38, 0xCA],
            accent_hover: [0x37, 0x30, 0xA3],
            primary_btn: [0x4F, 0x46, 0xE5],
            nav_bg: [0x43, 0x38, 0xCA],
            nav_hover: [0x37, 0x30, 0xA3],
            nav_active: [0x31, 0x2E, 0x81],
            selected_bg: [0xE0, 0xE7, 0xFF],
            bubble_self: [0xE0, 0xE7, 0xFF],
            bubble_quote: [0xC7, 0xD2, 0xFE],
        },
        (true, false, AccentPreset::Indigo) => AccentSpec {
            accent: [0x43, 0x38, 0xCA],
            accent_hover: [0x37, 0x30, 0xA3],
            primary_btn: [0x4F, 0x46, 0xE5],
            nav_bg: [0x37, 0x30, 0xA3],
            nav_hover: [0x31, 0x2E, 0x81],
            nav_active: [0x28, 0x24, 0x6E],
            selected_bg: [0xDC, 0xE4, 0xFF],
            bubble_self: [0xDC, 0xE4, 0xFF],
            bubble_quote: [0xC5, 0xD1, 0xFE],
        },
        (false, true, AccentPreset::Indigo) => AccentSpec {
            accent: [0x93, 0x9E, 0xFF],
            accent_hover: [0x7B, 0x88, 0xFA],
            primary_btn: [0x4F, 0x46, 0xE5],
            nav_bg: [0x16, 0x18, 0x2B],
            nav_hover: [0x23, 0x26, 0x42],
            nav_active: [0x2D, 0x31, 0x54],
            selected_bg: [0x28, 0x2A, 0x4A],
            bubble_self: [0x28, 0x2A, 0x4A],
            bubble_quote: [0x1E, 0x20, 0x38],
        },
        (true, true, AccentPreset::Indigo) => AccentSpec {
            accent: [0x9B, 0xA5, 0xFF],
            accent_hover: [0x82, 0x8E, 0xFC],
            primary_btn: [0x4F, 0x46, 0xE5],
            nav_bg: [0x14, 0x16, 0x28],
            nav_hover: [0x21, 0x24, 0x3F],
            nav_active: [0x2A, 0x2E, 0x50],
            selected_bg: [0x26, 0x29, 0x48],
            bubble_self: [0x26, 0x29, 0x48],
            bubble_quote: [0x1C, 0x1F, 0x37],
        },
        (false, false, AccentPreset::Teal) => AccentSpec {
            accent: [0x0F, 0x76, 0x6E],
            accent_hover: [0x11, 0x5E, 0x59],
            primary_btn: [0x0F, 0x76, 0x6E],
            nav_bg: [0x0F, 0x76, 0x6E],
            nav_hover: [0x11, 0x5E, 0x59],
            nav_active: [0x13, 0x4E, 0x4A],
            selected_bg: [0xCC, 0xFB, 0xF1],
            bubble_self: [0xCC, 0xFB, 0xF1],
            bubble_quote: [0x99, 0xF6, 0xE4],
        },
        (true, false, AccentPreset::Teal) => AccentSpec {
            accent: [0x0D, 0x68, 0x61],
            accent_hover: [0x0F, 0x54, 0x4F],
            primary_btn: [0x0F, 0x76, 0x6E],
            nav_bg: [0x0B, 0x54, 0x4F],
            nav_hover: [0x09, 0x49, 0x45],
            nav_active: [0x08, 0x3D, 0x3A],
            selected_bg: [0xCA, 0xF7, 0xEE],
            bubble_self: [0xCA, 0xF7, 0xEE],
            bubble_quote: [0x9E, 0xF2, 0xE2],
        },
        (false, true, AccentPreset::Teal) => AccentSpec {
            accent: [0x2D, 0xD4, 0xBF],
            accent_hover: [0x14, 0xB8, 0xA6],
            primary_btn: [0x0F, 0x76, 0x6E],
            nav_bg: [0x0E, 0x1D, 0x1E],
            nav_hover: [0x16, 0x2D, 0x2E],
            nav_active: [0x1D, 0x3B, 0x3C],
            selected_bg: [0x16, 0x35, 0x35],
            bubble_self: [0x16, 0x35, 0x35],
            bubble_quote: [0x10, 0x26, 0x26],
        },
        (true, true, AccentPreset::Teal) => AccentSpec {
            accent: [0x38, 0xDD, 0xC8],
            accent_hover: [0x1D, 0xC4, 0xB0],
            primary_btn: [0x0F, 0x76, 0x6E],
            nav_bg: [0x0D, 0x1B, 0x1D],
            nav_hover: [0x15, 0x2B, 0x2D],
            nav_active: [0x1C, 0x39, 0x3B],
            selected_bg: [0x15, 0x33, 0x34],
            bubble_self: [0x15, 0x33, 0x34],
            bubble_quote: [0x0F, 0x25, 0x26],
        },
        (false, false, AccentPreset::Violet) => AccentSpec {
            accent: [0x6D, 0x28, 0xD9],
            accent_hover: [0x5B, 0x21, 0xB6],
            primary_btn: [0x7C, 0x3A, 0xED],
            nav_bg: [0x6D, 0x28, 0xD9],
            nav_hover: [0x5B, 0x21, 0xB6],
            nav_active: [0x4C, 0x1D, 0x95],
            selected_bg: [0xED, 0xE9, 0xFE],
            bubble_self: [0xED, 0xE9, 0xFE],
            bubble_quote: [0xDD, 0xD6, 0xFE],
        },
        (true, false, AccentPreset::Violet) => AccentSpec {
            accent: [0x6D, 0x28, 0xD9],
            accent_hover: [0x5B, 0x21, 0xB6],
            primary_btn: [0x7C, 0x3A, 0xED],
            nav_bg: [0x5B, 0x21, 0xB6],
            nav_hover: [0x4C, 0x1D, 0x95],
            nav_active: [0x3E, 0x16, 0x7A],
            selected_bg: [0xE9, 0xE3, 0xFE],
            bubble_self: [0xE9, 0xE3, 0xFE],
            bubble_quote: [0xD8, 0xCE, 0xFD],
        },
        (false, true, AccentPreset::Violet) => AccentSpec {
            accent: [0xA7, 0x8B, 0xFA],
            accent_hover: [0x8B, 0x5C, 0xF6],
            primary_btn: [0x7C, 0x3A, 0xED],
            nav_bg: [0x1B, 0x15, 0x29],
            nav_hover: [0x29, 0x20, 0x3D],
            nav_active: [0x35, 0x29, 0x4F],
            selected_bg: [0x2E, 0x24, 0x47],
            bubble_self: [0x2E, 0x24, 0x47],
            bubble_quote: [0x22, 0x1B, 0x36],
        },
        (true, true, AccentPreset::Violet) => AccentSpec {
            accent: [0xB0, 0x97, 0xFF],
            accent_hover: [0x95, 0x6E, 0xFC],
            primary_btn: [0x7C, 0x3A, 0xED],
            nav_bg: [0x19, 0x14, 0x27],
            nav_hover: [0x27, 0x1F, 0x3B],
            nav_active: [0x33, 0x28, 0x4C],
            selected_bg: [0x2C, 0x23, 0x45],
            bubble_self: [0x2C, 0x23, 0x45],
            bubble_quote: [0x20, 0x1A, 0x34],
        },
    };

    pal.accent_blue = rgba(spec.accent, 255);
    pal.accent_blue_hover = rgba(spec.accent_hover, 255);
    pal.primary_btn_bg = rgba(spec.primary_btn, 255);
    pal.nav_rail_bg = rgba(
        spec.nav_bg,
        if glass { if dark { 198 } else { 196 } } else { 255 },
    );
    pal.nav_rail_hover = rgba(
        spec.nav_hover,
        if glass { if dark { 214 } else { 212 } } else { 255 },
    );
    pal.nav_rail_active = rgba(spec.nav_active, if glass { 224 } else { 255 });
    pal.selected_bg = rgba(
        spec.selected_bg,
        if glass { if dark { 215 } else { 210 } } else { 255 },
    );
    pal.bubble_self = rgba(spec.bubble_self, if glass { 214 } else { 255 });
    pal.bubble_quote_bg = rgba(spec.bubble_quote, if glass { 216 } else { 255 });
    pal.selected_tint = rgba(
        spec.accent,
        if glass {
            if dark { 42 } else { 32 }
        } else if dark {
            38
        } else {
            28
        },
    );
}

pub fn resolve_palette(
    mode: ThemeMode,
    accent: AccentPreset,
    high_contrast_override: Option<bool>,
) -> ZaloPalette {
    let dark = resolve_dark_mode(mode);
    let high_contrast = high_contrast_override.unwrap_or_else(cached_os_high_contrast);
    if high_contrast {
        return high_contrast_palette(dark);
    }

    let glass = is_glass_theme(mode);
    let mut pal = match (glass, dark) {
        (true, true) => GLASS_DARK_PALETTE,
        (true, false) => GLASS_LIGHT_PALETTE,
        (false, true) => DARK_PALETTE,
        (false, false) => LIGHT_PALETTE,
    };
    apply_accent_preset(&mut pal, dark, glass, accent);
    pal
}

pub fn modal_shadow(dark: bool) -> Shadow {
    if dark {
        Shadow {
            offset: [0, 8],
            blur: 24,
            spread: 0,
            color: Color32::from_black_alpha(140),
        }
    } else {
        Shadow {
            offset: [0, 8],
            blur: 24,
            spread: 0,
            color: Color32::from_black_alpha(48),
        }
    }
}

pub fn popover_shadow(dark: bool) -> Shadow {
    if dark {
        Shadow {
            offset: [0, 4],
            blur: 14,
            spread: 0,
            color: Color32::from_black_alpha(115),
        }
    } else {
        Shadow {
            offset: [0, 4],
            blur: 14,
            spread: 0,
            color: Color32::from_black_alpha(36),
        }
    }
}

pub fn action_button<'a>(
    ui: &mut egui::Ui,
    enabled: bool,
    btn: egui::Button<'a>,
) -> egui::Response {
    let dark_surface = ui.visuals().dark_mode;
    let resp = ui.add_enabled(enabled, btn);
    if enabled {
        crate::ui::motion::paint_press_feedback(ui, &resp, 8.0, dark_surface);
        resp.on_hover_cursor(CursorIcon::PointingHand)
    } else {
        resp
    }
}

pub fn regular(text: impl Into<String>, size: f32, color: Color32) -> RichText {
    RichText::new(text.into())
        .font(FontId::new(scaled_size(size), FontFamily::Proportional))
        .color(color)
}

pub fn semibold(text: impl Into<String>, size: f32, color: Color32) -> RichText {
    RichText::new(text.into())
        .font(FontId::new(scaled_size(size), FontFamily::Name(FONT_SEMIBOLD.into())))
        .color(color)
}

pub fn bold(text: impl Into<String>, size: f32, color: Color32) -> RichText {
    RichText::new(text.into())
        .font(FontId::new(scaled_size(size), FontFamily::Name(FONT_BOLD.into())))
        .color(color)
}

pub fn apply_theme(ctx: &egui::Context, mode: ThemeMode) {
    apply_theme_full(ctx, mode, 1.0, AccentPreset::ZaloBlue, None);
}

pub fn apply_theme_with_scale(ctx: &egui::Context, mode: ThemeMode, font_scale: f32) {
    apply_theme_full(ctx, mode, font_scale, AccentPreset::ZaloBlue, None);
}

pub fn apply_theme_full(
    ctx: &egui::Context,
    mode: ThemeMode,
    font_scale: f32,
    accent: AccentPreset,
    high_contrast_override: Option<bool>,
) {
    let scale = if font_scale.is_finite() {
        font_scale.clamp(FONT_SCALE_MIN, FONT_SCALE_MAX)
    } else {
        1.0
    };
    CURRENT_FONT_SCALE_BITS.store(scale.to_bits(), Ordering::Relaxed);
    let dark_mode = resolve_dark_mode(mode);
    let pal = resolve_palette(mode, accent, high_contrast_override);
    let mut visuals = if dark_mode {
        Visuals::dark()
    } else {
        Visuals::light()
    };

    visuals.panel_fill = pal.sidebar_bg;
    visuals.window_fill = pal.card_bg;
    visuals.extreme_bg_color = pal.input_bg;
    visuals.faint_bg_color = pal.hover_bg;
    visuals.code_bg_color = pal.hover_bg;
    visuals.window_stroke = Stroke::new(1.0, pal.border);
    visuals.window_shadow = modal_shadow(dark_mode);
    visuals.popup_shadow = popover_shadow(dark_mode);
    visuals.selection.bg_fill = pal.primary_btn_bg;
    visuals.selection.stroke = Stroke::new(1.0, Color32::WHITE);
    visuals.hyperlink_color = pal.accent_blue;

    visuals.widgets.noninteractive.bg_fill = pal.card_bg;
    visuals.widgets.noninteractive.weak_bg_fill = pal.hover_bg;
    visuals.widgets.noninteractive.bg_stroke = Stroke::new(1.0, pal.border);
    visuals.widgets.noninteractive.fg_stroke = Stroke::new(1.0, pal.text_primary);
    visuals.widgets.noninteractive.corner_radius = CornerRadius::same(8);
    visuals.widgets.noninteractive.expansion = 0.0;

    visuals.widgets.inactive.bg_fill = pal.input_bg;
    visuals.widgets.inactive.weak_bg_fill = pal.hover_bg;
    visuals.widgets.inactive.bg_stroke = Stroke::new(1.0, pal.control_border);
    visuals.widgets.inactive.fg_stroke = Stroke::new(1.0, pal.text_primary);
    visuals.widgets.inactive.corner_radius = CornerRadius::same(8);
    visuals.widgets.inactive.expansion = 0.0;

    visuals.widgets.hovered.bg_fill = pal.hover_bg;
    visuals.widgets.hovered.weak_bg_fill = pal.hover_bg;
    visuals.widgets.hovered.bg_stroke = Stroke::new(1.0, pal.accent_blue);
    visuals.widgets.hovered.fg_stroke = Stroke::new(1.0, pal.text_primary);
    visuals.widgets.hovered.corner_radius = CornerRadius::same(8);
    visuals.widgets.hovered.expansion = 0.0;

    visuals.widgets.active.bg_fill = pal.selected_bg;
    visuals.widgets.active.weak_bg_fill = pal.selected_bg;
    visuals.widgets.active.bg_stroke = Stroke::new(1.2, pal.accent_blue);
    visuals.widgets.active.fg_stroke = Stroke::new(1.0, pal.text_primary);
    visuals.widgets.active.corner_radius = CornerRadius::same(8);
    visuals.widgets.active.expansion = -0.5;

    visuals.widgets.open.bg_fill = pal.selected_bg;
    visuals.widgets.open.weak_bg_fill = pal.hover_bg;
    visuals.widgets.open.bg_stroke = Stroke::new(1.0, pal.accent_blue);
    visuals.widgets.open.fg_stroke = Stroke::new(1.0, pal.text_primary);
    visuals.widgets.open.corner_radius = CornerRadius::same(8);
    visuals.widgets.open.expansion = 0.0;

    let mut style = egui::Style {
        visuals,
        animation_time: if cached_os_animations_enabled() {
            0.14
        } else {
            0.0
        },
        ..Default::default()
    };
    style.spacing.item_spacing = egui::vec2(8.0, 8.0);
    style.spacing.button_padding = egui::vec2(12.0, 8.0);
    style.spacing.window_margin = Margin::same(16);
    style.spacing.scroll = egui::style::ScrollStyle {
        floating: true,
        bar_width: 6.0,
        floating_width: 4.0,
        floating_allocated_width: 4.0,
        bar_inner_margin: 4.0,
        bar_outer_margin: 2.0,
        handle_min_length: 28.0,
        foreground_color: false,
        dormant_background_opacity: 0.0,
        active_background_opacity: 0.08,
        interact_background_opacity: 0.16,
        dormant_handle_opacity: 0.35,
        active_handle_opacity: 0.65,
        interact_handle_opacity: 0.85,
        ..Default::default()
    };

    style
        .text_styles
        .insert(TextStyle::Heading, FontId::new(18.0 * scale, FontFamily::Proportional));
    style
        .text_styles
        .insert(TextStyle::Body, FontId::new(14.0 * scale, FontFamily::Proportional));
    style
        .text_styles
        .insert(TextStyle::Button, FontId::new(13.5 * scale, FontFamily::Proportional));
    style
        .text_styles
        .insert(TextStyle::Small, FontId::new(12.0 * scale, FontFamily::Proportional));
    style
        .text_styles
        .insert(TextStyle::Monospace, FontId::new(13.5 * scale, FontFamily::Monospace));

    if dark_mode {
        ctx.set_theme(egui::ThemePreference::Dark);
        ctx.set_style_of(egui::Theme::Dark, style);
    } else {
        ctx.set_theme(egui::ThemePreference::Light);
        ctx.set_style_of(egui::Theme::Light, style);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    static FONT_SCALE_TEST_LOCK: Mutex<()> = Mutex::new(());

    #[test]
    fn dark_accent_and_light_pill_contrast_updated() {
        assert_eq!(DARK_PALETTE.accent_blue, Color32::from_rgb(0x4D, 0xA3, 0xFF));
        assert_eq!(DARK_PALETTE.primary_btn_bg, Color32::from_rgb(0x00, 0x68, 0xFF));
        assert_eq!(LIGHT_PALETTE.primary_btn_bg, Color32::from_rgb(0x00, 0x68, 0xFF));
        assert_eq!(LIGHT_PALETTE.timestamp_pill_bg.a(), 150);
    }

    #[test]
    fn semibold_and_bold_helpers_preserve_text_and_apply_theme_clamps_scale() {
        let _guard = FONT_SCALE_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let s = semibold("Xin chào", 15.0, LIGHT_PALETTE.text_primary);
        assert_eq!(s.text(), "Xin chào");
        let b = bold("Zalo", 18.0, DARK_PALETTE.accent_blue);
        assert_eq!(b.text(), "Zalo");

        let ctx = egui::Context::default();
        apply_theme_with_scale(&ctx, ThemeMode::Dark, 2.5);
        let body = ctx
            .style_of(egui::Theme::Dark)
            .text_styles
            .get(&TextStyle::Body)
            .expect("body text style")
            .size;
        assert!((body - 14.0 * FONT_SCALE_MAX).abs() < 0.01);

        apply_theme_with_scale(&ctx, ThemeMode::Light, 0.2);
        let small = ctx
            .style_of(egui::Theme::Light)
            .text_styles
            .get(&TextStyle::Small)
            .expect("small text style")
            .size;
        assert!((small - 12.0 * FONT_SCALE_MIN).abs() < 0.01);

        apply_theme(&ctx, ThemeMode::Light);
    }

    #[test]
    fn scaled_size_and_text_helpers_reflect_apply_theme_with_scale() {
        let _guard = FONT_SCALE_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let ctx = egui::Context::default();

        apply_theme_with_scale(&ctx, ThemeMode::Light, 1.2);
        assert!((current_font_scale() - 1.2).abs() < 1e-5);
        assert!((scaled_size(14.0) - 16.8).abs() < 1e-4);

        apply_theme_with_scale(&ctx, ThemeMode::Dark, 2.0);
        assert!((current_font_scale() - FONT_SCALE_MAX).abs() < 1e-5);
        assert!((scaled_size(20.0) - 30.0).abs() < 1e-4);
        assert!((scaled_size(40.0) - 56.0).abs() < 1e-4);

        apply_theme_with_scale(&ctx, ThemeMode::Light, 0.5);
        assert!((current_font_scale() - FONT_SCALE_MIN).abs() < 1e-5);
        assert!((scaled_size(8.0) - 8.0).abs() < 1e-4);
        assert!((scaled_size(15.0) - 12.0).abs() < 1e-4);

        let r = regular("Bình thường", 14.0, LIGHT_PALETTE.text_primary);
        assert_eq!(r.text(), "Bình thường");
        let s = semibold("Vừa", 14.0, LIGHT_PALETTE.text_primary);
        assert_eq!(s.text(), "Vừa");
        let b = bold("Đậm", 14.0, LIGHT_PALETTE.text_primary);
        assert_eq!(b.text(), "Đậm");

        apply_theme(&ctx, ThemeMode::Light);
    }

    fn relative_luminance(c: Color32) -> f64 {
        fn channel(v: u8) -> f64 {
            let s = f64::from(v) / 255.0;
            if s <= 0.04045 {
                s / 12.92
            } else {
                ((s + 0.055) / 1.055).powf(2.4)
            }
        }
        0.2126 * channel(c.r()) + 0.7152 * channel(c.g()) + 0.0722 * channel(c.b())
    }

    fn contrast_ratio(a: Color32, b: Color32) -> f64 {
        let la = relative_luminance(a);
        let lb = relative_luminance(b);
        let (hi, lo) = if la >= lb { (la, lb) } else { (lb, la) };
        (hi + 0.05) / (lo + 0.05)
    }

    fn composite_over(fg: Color32, bg: Color32) -> Color32 {
        bg.blend(fg)
    }

    #[test]
    fn semantic_tokens_meet_wcag_aa_contrast_in_light_and_dark() {
        for (name, pal) in [("light", LIGHT_PALETTE), ("dark", DARK_PALETTE)] {
            for (bg_name, bg) in [
                ("card_bg", pal.card_bg),
                ("hover_bg", pal.hover_bg),
                ("bubble_self", pal.bubble_self),
                ("bubble_peer", pal.bubble_peer),
            ] {
                for (token_name, fg) in [
                    ("text_primary", pal.text_primary),
                    ("text_secondary", pal.text_secondary),
                    ("text_muted", pal.text_muted),
                    ("danger_red", pal.danger_red),
                    ("accent_blue", pal.accent_blue),
                    ("reminder_accent", pal.reminder_accent),
                    ("important_red", pal.important_red),
                    ("hidden_lock_accent", pal.hidden_lock_accent),
                    ("recording_red", pal.recording_red),
                ] {
                    let ratio = contrast_ratio(fg, bg);
                    assert!(
                        ratio >= 4.5,
                        "{name} {token_name} on {bg_name} contrast {ratio:.2} < 4.5"
                    );
                }
            }

            for (bg_name, bg) in [
                ("card_bg", pal.card_bg),
                ("sidebar_bg", pal.sidebar_bg),
                ("pin_banner_bg", pal.pin_banner_bg),
            ] {
                let pin_ratio = contrast_ratio(pal.pin_amber, bg);
                assert!(
                    pin_ratio >= 4.5,
                    "{name} pin_amber on {bg_name} contrast {pin_ratio:.2} < 4.5"
                );
            }

            for (bg_name, bg) in [("card_bg", pal.card_bg), ("header_bg", pal.header_bg)] {
                let online_ratio = contrast_ratio(pal.online_text, bg);
                assert!(
                    online_ratio >= 4.5,
                    "{name} online_text on {bg_name} contrast {online_ratio:.2} < 4.5"
                );
            }

            for (token_name, solid_bg) in [
                ("primary_btn_bg", pal.primary_btn_bg),
                ("danger_btn_bg", pal.danger_btn_bg),
                ("unread_badge_bg", pal.unread_badge_bg),
                ("muted_badge_bg", pal.muted_badge_bg),
                ("toast_bg", pal.toast_bg),
            ] {
                let ratio = contrast_ratio(Color32::WHITE, solid_bg);
                assert!(
                    ratio >= 4.5,
                    "{name} white on {token_name} contrast {ratio:.2} < 4.5"
                );
            }

            assert!(
                contrast_ratio(pal.danger_red, pal.danger_banner_bg) >= 4.5,
                "{name} danger_red on danger_banner_bg"
            );
            assert!(
                contrast_ratio(pal.text_primary, pal.pin_banner_bg) >= 4.5,
                "{name} text_primary on pin_banner_bg"
            );
            assert!(
                contrast_ratio(pal.text_secondary, pal.pin_banner_bg) >= 4.5,
                "{name} text_secondary on pin_banner_bg"
            );

            let pill_on_chat = composite_over(pal.timestamp_pill_bg, pal.chat_bg);
            assert!(
                contrast_ratio(Color32::WHITE, pill_on_chat) >= 4.5,
                "{name} white on timestamp_pill_bg"
            );
            assert!(
                contrast_ratio(pal.timestamp_seen_text, pill_on_chat) >= 4.5,
                "{name} timestamp_seen_text on timestamp_pill_bg"
            );

            assert!(pal.selected_tint.a() > 0 && pal.selected_tint.a() < 128);
            assert!(pal.scrim_bg.a() >= 100);
        }
    }

    #[test]
    fn accent_presets_maintain_wcag_aa_contrast_and_apply_theme_full_works() {
        let _guard = FONT_SCALE_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let ctx = egui::Context::default();
        for mode in [ThemeMode::Light, ThemeMode::Dark] {
            for accent in [
                AccentPreset::ZaloBlue,
                AccentPreset::Indigo,
                AccentPreset::Teal,
                AccentPreset::Violet,
            ] {
                let pal = palette_with_accent(mode, accent);
                assert!(
                    contrast_ratio(pal.accent_blue, pal.card_bg) >= 4.5,
                    "{mode:?} {accent:?} accent_blue on card_bg"
                );
                assert!(
                    contrast_ratio(pal.accent_blue, pal.hover_bg) >= 4.5,
                    "{mode:?} {accent:?} accent_blue on hover_bg"
                );
                assert!(
                    contrast_ratio(Color32::WHITE, pal.primary_btn_bg) >= 4.5,
                    "{mode:?} {accent:?} white on primary_btn_bg"
                );
                apply_theme_full(&ctx, mode, 1.0, accent, None);
                let style = ctx.style_of(if resolve_dark_mode(mode) {
                    egui::Theme::Dark
                } else {
                    egui::Theme::Light
                });
                assert_eq!(style.visuals.widgets.open.expansion, 0.0);
                assert_eq!(style.visuals.widgets.hovered.expansion, 0.0);
                assert_eq!(style.visuals.widgets.inactive.bg_stroke.color, pal.control_border);

                apply_theme_full(&ctx, mode, 1.0, accent, Some(true));
                let hc_pal = high_contrast_palette(resolve_dark_mode(mode));
                let hc_style = ctx.style_of(if resolve_dark_mode(mode) {
                    egui::Theme::Dark
                } else {
                    egui::Theme::Light
                });
                assert_eq!(hc_style.visuals.window_fill, hc_pal.card_bg);
                assert_eq!(hc_style.visuals.extreme_bg_color, hc_pal.input_bg);
                assert_eq!(hc_style.visuals.window_stroke.color, hc_pal.border);
                assert_eq!(
                    hc_style.visuals.widgets.inactive.bg_stroke.color,
                    hc_pal.control_border
                );
                assert_eq!(hc_style.visuals.selection.bg_fill, hc_pal.primary_btn_bg);
            }
        }
        apply_theme(&ctx, ThemeMode::Light);
    }

    #[test]
    fn resolve_dark_mode_and_is_glass_theme_handle_all_variants() {
        let _guard = FONT_SCALE_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        assert!(!resolve_dark_mode(ThemeMode::Light));
        assert!(!resolve_dark_mode(ThemeMode::GlassLight));
        assert!(resolve_dark_mode(ThemeMode::Dark));
        assert!(resolve_dark_mode(ThemeMode::GlassDark));
        assert!(!is_glass_theme(ThemeMode::Light));
        assert!(!is_glass_theme(ThemeMode::Dark));
        assert!(!is_glass_theme(ThemeMode::System));
        assert!(is_glass_theme(ThemeMode::GlassLight));
        assert!(is_glass_theme(ThemeMode::GlassDark));
        let sys_dark = resolve_dark_mode(ThemeMode::System);
        assert_eq!(sys_dark, crate::platform::is_system_dark_mode());
        let ctx = egui::Context::default();
        apply_theme(&ctx, ThemeMode::System);
    }

    #[test]
    fn glass_themes_preserve_translucency_and_meet_composited_wcag_aa() {
        let _guard = FONT_SCALE_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let ctx = egui::Context::default();
        let light_backdrops = [
            ("slate", Color32::from_rgb(0xDC, 0xE6, 0xF2)),
            ("white", Color32::from_rgb(0xFF, 0xFF, 0xFF)),
        ];
        let dark_backdrops = [("obsidian", Color32::from_rgb(0x12, 0x18, 0x22))];

        for (mode, backdrops) in [
            (ThemeMode::GlassLight, &light_backdrops[..]),
            (ThemeMode::GlassDark, &dark_backdrops[..]),
        ] {
            for accent in [
                AccentPreset::ZaloBlue,
                AccentPreset::Indigo,
                AccentPreset::Teal,
                AccentPreset::Violet,
            ] {
                let pal = resolve_palette(mode, accent, Some(false));
                for (surface_name, c) in [
                    ("chat_bg", pal.chat_bg),
                    ("sidebar_bg", pal.sidebar_bg),
                    ("nav_rail_bg", pal.nav_rail_bg),
                    ("header_bg", pal.header_bg),
                    ("card_bg", pal.card_bg),
                    ("input_bg", pal.input_bg),
                    ("hover_bg", pal.hover_bg),
                    ("selected_bg", pal.selected_bg),
                    ("pinned_bg", pal.pinned_bg),
                    ("bubble_self", pal.bubble_self),
                    ("bubble_peer", pal.bubble_peer),
                    ("bubble_quote_bg", pal.bubble_quote_bg),
                    ("reaction_bg", pal.reaction_bg),
                    ("border", pal.border),
                ] {
                    assert!(
                        c.a() > 0 && c.a() < 255,
                        "{mode:?} {accent:?} {surface_name} should be translucent, got a={}",
                        c.a()
                    );
                }

                apply_theme_full(&ctx, mode, 1.0, accent, Some(false));
                let style = ctx.style_of(if resolve_dark_mode(mode) {
                    egui::Theme::Dark
                } else {
                    egui::Theme::Light
                });
                assert_eq!(style.visuals.panel_fill, pal.sidebar_bg);
                assert_eq!(style.visuals.window_fill, pal.card_bg);
                assert_eq!(style.visuals.extreme_bg_color, pal.input_bg);
                assert_eq!(style.visuals.faint_bg_color, pal.hover_bg);
                assert_eq!(style.visuals.window_stroke.color, pal.border);
                assert_eq!(style.visuals.widgets.noninteractive.bg_fill, pal.card_bg);
                assert_eq!(style.visuals.widgets.inactive.bg_fill, pal.input_bg);
                assert_eq!(style.visuals.widgets.hovered.bg_fill, pal.hover_bg);
                assert_eq!(style.visuals.widgets.active.bg_fill, pal.selected_bg);

                for &(backdrop_name, backdrop) in backdrops {
                    for (bg_name, raw_bg) in [
                        ("card_bg", pal.card_bg),
                        ("hover_bg", pal.hover_bg),
                        ("selected_bg", pal.selected_bg),
                        ("bubble_self", pal.bubble_self),
                        ("bubble_peer", pal.bubble_peer),
                        ("sidebar_bg", pal.sidebar_bg),
                        ("header_bg", pal.header_bg),
                    ] {
                        let bg = composite_over(raw_bg, backdrop);
                        for (token_name, fg) in [
                            ("text_primary", pal.text_primary),
                            ("text_secondary", pal.text_secondary),
                            ("text_muted", pal.text_muted),
                            ("accent_blue", pal.accent_blue),
                            ("danger_red", pal.danger_red),
                            ("reminder_accent", pal.reminder_accent),
                            ("important_red", pal.important_red),
                            ("hidden_lock_accent", pal.hidden_lock_accent),
                            ("recording_red", pal.recording_red),
                        ] {
                            let ratio = contrast_ratio(fg, bg);
                            assert!(
                                ratio >= 4.5,
                                "{mode:?} {accent:?} over {backdrop_name}: {token_name} on {bg_name} contrast {ratio:.2} < 4.5"
                            );
                        }
                    }

                    let nav_bg = composite_over(pal.nav_rail_bg, backdrop);
                    assert!(
                        contrast_ratio(Color32::WHITE, nav_bg) >= 4.5,
                        "{mode:?} {accent:?} over {backdrop_name}: white on nav_rail_bg"
                    );
                    let pin_bg = composite_over(pal.pin_banner_bg, backdrop);
                    assert!(contrast_ratio(pal.pin_amber, pin_bg) >= 4.5);
                    assert!(contrast_ratio(pal.text_primary, pin_bg) >= 4.5);
                    let danger_bg = composite_over(pal.danger_banner_bg, backdrop);
                    assert!(contrast_ratio(pal.danger_red, danger_bg) >= 4.5);
                    let header_bg = composite_over(pal.header_bg, backdrop);
                    assert!(contrast_ratio(pal.online_text, header_bg) >= 4.5);
                    let chat_bg = composite_over(pal.chat_bg, backdrop);
                    let pill_bg = composite_over(pal.timestamp_pill_bg, chat_bg);
                    assert!(contrast_ratio(Color32::WHITE, pill_bg) >= 4.5);
                    assert!(contrast_ratio(pal.timestamp_seen_text, pill_bg) >= 4.5);
                    let toast_bg = composite_over(pal.toast_bg, backdrop);
                    assert!(contrast_ratio(Color32::WHITE, toast_bg) >= 4.5);
                }
            }

            let hc_pal = resolve_palette(mode, AccentPreset::ZaloBlue, Some(true));
            assert_eq!(hc_pal.card_bg.a(), 255);
            assert_eq!(hc_pal.sidebar_bg.a(), 255);
        }

        apply_theme(&ctx, ThemeMode::Light);
    }

    #[test]
    fn high_contrast_palettes_meet_wcag_aa_and_dark_nav_rail_accents_tint() {
        for (name, pal) in [
            ("hc_light", high_contrast_palette(false)),
            ("hc_dark", high_contrast_palette(true)),
        ] {
            for (bg_name, bg) in [
                ("card_bg", pal.card_bg),
                ("hover_bg", pal.hover_bg),
                ("bubble_self", pal.bubble_self),
                ("bubble_peer", pal.bubble_peer),
            ] {
                for (token_name, fg) in [
                    ("text_primary", pal.text_primary),
                    ("text_secondary", pal.text_secondary),
                    ("text_muted", pal.text_muted),
                    ("danger_red", pal.danger_red),
                    ("accent_blue", pal.accent_blue),
                    ("reminder_accent", pal.reminder_accent),
                    ("important_red", pal.important_red),
                    ("hidden_lock_accent", pal.hidden_lock_accent),
                    ("recording_red", pal.recording_red),
                ] {
                    let ratio = contrast_ratio(fg, bg);
                    assert!(
                        ratio >= 4.5,
                        "{name} {token_name} on {bg_name} contrast {ratio:.2} < 4.5"
                    );
                }
            }
            for (token_name, solid_bg) in [
                ("primary_btn_bg", pal.primary_btn_bg),
                ("danger_btn_bg", pal.danger_btn_bg),
                ("unread_badge_bg", pal.unread_badge_bg),
                ("muted_badge_bg", pal.muted_badge_bg),
                ("toast_bg", pal.toast_bg),
            ] {
                let ratio = contrast_ratio(Color32::WHITE, solid_bg);
                assert!(
                    ratio >= 4.5,
                    "{name} white on {token_name} contrast {ratio:.2} < 4.5"
                );
            }
            assert!(contrast_ratio(pal.pin_amber, pal.pin_banner_bg) >= 4.5);
            assert!(contrast_ratio(pal.danger_red, pal.danger_banner_bg) >= 4.5);
            assert!(contrast_ratio(pal.online_text, pal.header_bg) >= 4.5);
            assert!(contrast_ratio(pal.control_border, pal.card_bg) >= 7.0);
        }

        let hc_light = resolve_palette(ThemeMode::Light, AccentPreset::Violet, Some(true));
        assert_eq!(hc_light.text_primary, HIGH_CONTRAST_LIGHT_PALETTE.text_primary);
        assert_eq!(hc_light.border, HIGH_CONTRAST_LIGHT_PALETTE.border);

        let hc_dark = resolve_palette(ThemeMode::Dark, AccentPreset::Teal, Some(true));
        assert_eq!(hc_dark.text_primary, HIGH_CONTRAST_DARK_PALETTE.text_primary);
        assert_eq!(hc_dark.border, HIGH_CONTRAST_DARK_PALETTE.border);

        let base_dark = resolve_palette(ThemeMode::Dark, AccentPreset::ZaloBlue, Some(false));
        let indigo_dark = resolve_palette(ThemeMode::Dark, AccentPreset::Indigo, Some(false));
        let teal_dark = resolve_palette(ThemeMode::Dark, AccentPreset::Teal, Some(false));
        let violet_dark = resolve_palette(ThemeMode::Dark, AccentPreset::Violet, Some(false));

        assert_ne!(indigo_dark.nav_rail_bg, base_dark.nav_rail_bg);
        assert_ne!(teal_dark.nav_rail_bg, base_dark.nav_rail_bg);
        assert_ne!(violet_dark.nav_rail_bg, base_dark.nav_rail_bg);
        assert_ne!(indigo_dark.nav_rail_bg, teal_dark.nav_rail_bg);
        for pal in [base_dark, indigo_dark, teal_dark, violet_dark] {
            assert!(contrast_ratio(Color32::WHITE, pal.nav_rail_bg) >= 7.0);
        }
    }

    #[test]
    fn os_theme_ttl_cache_returns_consistent_values_and_expires_after_ttl() {
        let dark_first = cached_os_dark_mode();
        let dark_second = cached_os_dark_mode();
        assert_eq!(dark_first, dark_second);
        assert_eq!(resolve_dark_mode(ThemeMode::System), dark_first);

        let hc_first = cached_os_high_contrast();
        let hc_second = cached_os_high_contrast();
        assert_eq!(hc_first, hc_second);

        let sys_pal = resolve_palette(ThemeMode::System, AccentPreset::ZaloBlue, None);
        let expected_hc_pal = high_contrast_palette(dark_first);
        if hc_first {
            assert_eq!(sys_pal.text_primary, expected_hc_pal.text_primary);
        }

        let local_cache: Mutex<Option<(Instant, bool)>> = Mutex::new(None);
        let mut calls = 0usize;
        let t0 = Instant::now();

        let v1 = cached_ttl_bool_at(&local_cache, t0, OS_QUERY_CACHE_TTL, || {
            calls += 1;
            true
        });
        let v2 = cached_ttl_bool_at(
            &local_cache,
            t0 + Duration::from_secs(1),
            OS_QUERY_CACHE_TTL,
            || {
                calls += 1;
                false
            },
        );
        let v3 = cached_ttl_bool_at(
            &local_cache,
            t0 + Duration::from_secs(2),
            OS_QUERY_CACHE_TTL,
            || {
                calls += 1;
                false
            },
        );

        assert!(v1);
        assert!(v2);
        assert!(!v3);
        assert_eq!(calls, 2);
    }

    #[test]
    fn scaled_ui_allows_large_dimensions_and_sanitizes_invalid_inputs() {
        assert!(scaled_ui(156.0) >= 132.0);
        assert_eq!(scaled_ui(f32::NAN), 1.0);
        assert_eq!(scaled_ui(f32::INFINITY), 1.0);
        assert_eq!(scaled_ui(f32::NEG_INFINITY), 1.0);
        assert_eq!(scaled_ui(-10.0), 1.0);
    }

    #[test]
    fn style_animation_time_and_active_press_expansion_configured() {
        let _guard = FONT_SCALE_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        assert_eq!(cached_os_animations_enabled(), cached_os_animations_enabled());
        let ctx = egui::Context::default();
        apply_theme_full(&ctx, ThemeMode::Light, 1.0, AccentPreset::ZaloBlue, Some(false));
        let style = ctx.style_of(egui::Theme::Light);
        assert!(style.animation_time <= 0.15);
        assert!((style.visuals.widgets.active.expansion - (-0.5)).abs() < 1e-4);
        assert_eq!(style.visuals.widgets.hovered.expansion, 0.0);
        assert_eq!(style.visuals.widgets.open.expansion, 0.0);
    }
}
