use egui::{Align2, Color32, CornerRadius, FontId, Pos2, Rect, Sense, Stroke, Vec2, pos2};

use crate::runtime::RuntimeHandle;
use crate::state::{AppState, UiCommand};
use crate::theme::{self, LIGHT_PALETTE, ZaloPalette};

const AVATAR_COLORS: &[Color32] = &[
    Color32::from_rgb(0x00, 0x68, 0xFF),
    Color32::from_rgb(0x15, 0x80, 0x3D),
    Color32::from_rgb(0x0F, 0x76, 0x6E),
    Color32::from_rgb(0x7C, 0x3A, 0xED),
    Color32::from_rgb(0xDB, 0x27, 0x77),
    Color32::from_rgb(0xC2, 0x41, 0x0C),
    Color32::from_rgb(0x25, 0x63, 0xEB),
    Color32::from_rgb(0x03, 0x69, 0xA1),
];

pub fn image_key_for_url(prefix: &str, url: &str) -> String {
    format!("{prefix}:{}", url.trim())
}

pub fn ensure_image_texture(
    state: &mut AppState,
    runtime: &RuntimeHandle,
    key: &str,
    url: &str,
) -> Option<egui::TextureId> {
    let trimmed_url = url.trim();
    if trimmed_url.is_empty() {
        return None;
    }
    if state.textures.contains_key(key) {
        state.touch_texture(key);
        return state.textures.get(key).map(|t| t.id());
    }
    let now_ms = chrono::Utc::now().timestamp_millis();
    if !state.pending_image_requests.contains(key) && !state.is_image_failed(key, now_ms) {
        state.pending_image_requests.insert(key.to_string());
        runtime.send(UiCommand::LoadImage {
            key: key.to_string(),
            url: trimmed_url.to_string(),
        });
    }
    None
}

pub fn aspect_fill_uv(tex_size: Vec2, target_size: Vec2) -> Rect {
    if !tex_size.x.is_finite()
        || !tex_size.y.is_finite()
        || !target_size.x.is_finite()
        || !target_size.y.is_finite()
        || tex_size.x <= 0.0
        || tex_size.y <= 0.0
        || target_size.x <= 0.0
        || target_size.y <= 0.0
    {
        return Rect::from_min_max(pos2(0.0, 0.0), pos2(1.0, 1.0));
    }

    let tex_aspect = tex_size.x / tex_size.y;
    let target_aspect = target_size.x / target_size.y;
    if (tex_aspect - target_aspect).abs() <= 1e-6 {
        Rect::from_min_max(pos2(0.0, 0.0), pos2(1.0, 1.0))
    } else if tex_aspect > target_aspect {
        let visible_w = (target_aspect / tex_aspect).clamp(0.0, 1.0);
        let pad_x = (1.0 - visible_w) * 0.5;
        Rect::from_min_max(pos2(pad_x, 0.0), pos2(1.0 - pad_x, 1.0))
    } else {
        let visible_h = (tex_aspect / target_aspect).clamp(0.0, 1.0);
        let pad_y = (1.0 - visible_h) * 0.5;
        Rect::from_min_max(pos2(0.0, pad_y), pos2(1.0, 1.0 - pad_y))
    }
}

pub fn square_center_uv(tex_size: Vec2) -> Rect {
    aspect_fill_uv(tex_size, Vec2::splat(1.0))
}

fn circle_corner_radius(diameter: f32) -> CornerRadius {
    CornerRadius::same((diameter * 0.5).round().clamp(1.0, 255.0) as u8)
}

fn paint_circular_avatar_core(
    ui: &egui::Ui,
    rect: Rect,
    diameter: f32,
    tex: Option<&egui::TextureHandle>,
    seed_name: &str,
) {
    if let Some(tex) = tex {
        let uv = square_center_uv(tex.size_vec2());
        egui::Image::new(tex)
            .uv(uv)
            .fit_to_exact_size(Vec2::splat(diameter))
            .corner_radius(circle_corner_radius(diameter))
            .paint_at(ui, rect);
    } else {
        let bg = deterministic_color(seed_name);
        ui.painter()
            .circle_filled(rect.center(), diameter * 0.5, bg);
        let initials = extract_initials(seed_name);
        ui.painter().text(
            rect.center(),
            Align2::CENTER_CENTER,
            initials,
            FontId::proportional((diameter * 0.38).max(9.0)),
            Color32::WHITE,
        );
    }
}

fn paint_online_indicator(
    ui: &egui::Ui,
    rect: Rect,
    diameter: f32,
    online_color: Color32,
    ring_bg: Color32,
) {
    let dot_r = (diameter * 0.14).clamp(4.0, 6.5);
    let dot_center = Pos2::new(rect.right() - dot_r, rect.bottom() - dot_r);
    ui.painter().circle(
        dot_center,
        dot_r,
        online_color,
        Stroke::new(2.0, ring_bg),
    );
}

#[allow(clippy::too_many_arguments)]
pub fn draw_avatar(
    ui: &mut egui::Ui,
    state: &mut AppState,
    runtime: &RuntimeHandle,
    pal: &ZaloPalette,
    url: &str,
    display_name: &str,
    diameter: f32,
    online: bool,
    is_cloud: bool,
) -> egui::Response {
    draw_avatar_on(
        ui,
        state,
        runtime,
        pal,
        url,
        display_name,
        diameter,
        online,
        is_cloud,
        pal.sidebar_bg,
    )
}

fn load_avatar_texture_for_frame(
    state: &mut AppState,
    runtime: &RuntimeHandle,
    prefix: &str,
    url: &str,
    near_vp: bool,
    on_screen: bool,
) -> Option<egui::TextureHandle> {
    if url.is_empty() {
        return None;
    }
    let key = image_key_for_url(prefix, url);
    if near_vp {
        let _ = ensure_image_texture(state, runtime, &key, url);
    }
    if on_screen {
        state.get_texture_touch(&key)
    } else {
        None
    }
}

#[allow(clippy::too_many_arguments)]
fn paint_avatar_with_decorations(
    ui: &egui::Ui,
    rect: Rect,
    diameter: f32,
    tex: Option<&egui::TextureHandle>,
    display_name: &str,
    dot_color: Option<Color32>,
    ring_bg: Color32,
    outer_ring: Option<Stroke>,
) {
    paint_circular_avatar_core(ui, rect, diameter, tex, display_name);
    if let Some(ring_stroke) = outer_ring {
        ui.painter()
            .circle_stroke(rect.center(), diameter * 0.5, ring_stroke);
    }
    if let Some(color) = dot_color {
        paint_online_indicator(ui, rect, diameter, color, ring_bg);
    }
}

#[allow(clippy::too_many_arguments)]
fn draw_avatar_impl(
    ui: &mut egui::Ui,
    state: &mut AppState,
    runtime: &RuntimeHandle,
    pal: &ZaloPalette,
    url: &str,
    display_name: &str,
    diameter: f32,
    dot_color: Option<Color32>,
    is_cloud: bool,
    ring_bg: Color32,
    outer_ring: Option<Stroke>,
    sense: Sense,
) -> egui::Response {
    let (rect, response) = ui.allocate_exact_size(Vec2::splat(diameter), sense);
    let on_screen = ui.is_rect_visible(rect);
    let near_vp = !ui.is_sizing_pass() && ui.is_rect_visible(rect.expand(240.0));
    if !on_screen && !near_vp {
        return response;
    }
    let trimmed_url = url.trim();
    let tex_opt = if is_cloud {
        None
    } else {
        load_avatar_texture_for_frame(state, runtime, "avt", trimmed_url, near_vp, on_screen)
    };

    if !on_screen {
        return response;
    }

    if is_cloud {
        ui.painter()
            .circle_filled(rect.center(), diameter * 0.5, pal.accent_blue);
        crate::ui::icons::paint_icon(
            ui.painter(),
            rect.center(),
            diameter * 0.56,
            crate::ui::icons::IconKind::Cloud,
            Color32::WHITE,
        );
        if let Some(ring_stroke) = outer_ring {
            ui.painter()
                .circle_stroke(rect.center(), diameter * 0.5, ring_stroke);
        }
    } else {
        paint_avatar_with_decorations(
            ui,
            rect,
            diameter,
            tex_opt.as_ref(),
            display_name,
            dot_color,
            ring_bg,
            outer_ring,
        );
    }

    response
}

#[allow(clippy::too_many_arguments)]
pub fn draw_profile_hero_avatar(
    ui: &mut egui::Ui,
    state: &mut AppState,
    runtime: &RuntimeHandle,
    _pal: &ZaloPalette,
    hd_url: &str,
    fallback_url: &str,
    display_name: &str,
    diameter: f32,
    dot_color: Option<Color32>,
    ring_bg: Color32,
    outer_ring: Option<Stroke>,
) -> egui::Response {
    let (rect, response) = ui.allocate_exact_size(Vec2::splat(diameter), Sense::click());
    let on_screen = ui.is_rect_visible(rect);
    let near_vp = !ui.is_sizing_pass() && ui.is_rect_visible(rect.expand(240.0));
    if !on_screen && !near_vp {
        return response;
    }
    let hd_trimmed = hd_url.trim();
    let fb_trimmed = fallback_url.trim();
    let hd_tex =
        load_avatar_texture_for_frame(state, runtime, "profile_avt", hd_trimmed, near_vp, on_screen);
    let fb_tex = if hd_tex.is_none() {
        load_avatar_texture_for_frame(state, runtime, "avt", fb_trimmed, near_vp, on_screen)
    } else {
        None
    };
    let tex_opt = hd_tex.or(fb_tex);

    if !on_screen {
        return response;
    }

    paint_avatar_with_decorations(
        ui,
        rect,
        diameter,
        tex_opt.as_ref(),
        display_name,
        dot_color,
        ring_bg,
        outer_ring,
    );

    response
}

#[allow(clippy::too_many_arguments)]
pub fn draw_avatar_with_status(
    ui: &mut egui::Ui,
    state: &mut AppState,
    runtime: &RuntimeHandle,
    pal: &ZaloPalette,
    url: &str,
    display_name: &str,
    diameter: f32,
    dot_color: Option<Color32>,
    is_cloud: bool,
    ring_bg: Color32,
    outer_ring: Option<Stroke>,
) -> egui::Response {
    draw_avatar_impl(
        ui,
        state,
        runtime,
        pal,
        url,
        display_name,
        diameter,
        dot_color,
        is_cloud,
        ring_bg,
        outer_ring,
        Sense::click(),
    )
}

#[allow(clippy::too_many_arguments)]
pub fn draw_avatar_on(
    ui: &mut egui::Ui,
    state: &mut AppState,
    runtime: &RuntimeHandle,
    pal: &ZaloPalette,
    url: &str,
    display_name: &str,
    diameter: f32,
    online: bool,
    is_cloud: bool,
    ring_bg: Color32,
) -> egui::Response {
    draw_avatar_with_status(
        ui,
        state,
        runtime,
        pal,
        url,
        display_name,
        diameter,
        online.then_some(pal.online_green),
        is_cloud,
        ring_bg,
        None,
    )
}

#[allow(clippy::too_many_arguments)]
pub fn draw_avatar_static_on(
    ui: &mut egui::Ui,
    state: &mut AppState,
    runtime: &RuntimeHandle,
    pal: &ZaloPalette,
    url: &str,
    display_name: &str,
    diameter: f32,
    online: bool,
    is_cloud: bool,
    ring_bg: Color32,
) -> egui::Response {
    draw_avatar_impl(
        ui,
        state,
        runtime,
        pal,
        url,
        display_name,
        diameter,
        online.then_some(pal.online_green),
        is_cloud,
        ring_bg,
        None,
        Sense::hover(),
    )
}

pub fn draw_avatar_with_online(
    ui: &mut egui::Ui,
    size: f32,
    tex: Option<&egui::TextureHandle>,
    initials: &str,
    online: bool,
) -> egui::Response {
    let ring_bg = ui.visuals().panel_fill;
    draw_avatar_with_online_on(ui, size, tex, initials, online, ring_bg)
}

pub fn draw_avatar_with_online_on(
    ui: &mut egui::Ui,
    size: f32,
    tex: Option<&egui::TextureHandle>,
    initials: &str,
    online: bool,
    ring_bg: Color32,
) -> egui::Response {
    let (rect, response) = ui.allocate_exact_size(Vec2::splat(size), Sense::click());
    paint_circular_avatar_core(ui, rect, size, tex, initials);
    if online {
        paint_online_indicator(ui, rect, size, LIGHT_PALETTE.online_green, ring_bg);
    }
    response
}

fn format_collage_overflow_label(total_members: usize, shown_avatars: usize) -> Option<String> {
    if total_members > 4 && shown_avatars >= 3 {
        let extra = total_members.saturating_sub(3);
        if extra > 99 {
            Some("+99".to_string())
        } else {
            Some(format!("+{extra}"))
        }
    } else {
        None
    }
}

pub fn draw_group_collage_avatar(
    ui: &mut egui::Ui,
    diameter: f32,
    member_tiles: &[(Option<egui::TextureHandle>, String)],
    fallback_seed: &str,
) -> egui::Response {
    draw_group_collage_avatar_with_count(
        ui,
        diameter,
        member_tiles,
        member_tiles.len(),
        fallback_seed,
    )
}

pub fn draw_group_collage_avatar_with_count(
    ui: &mut egui::Ui,
    diameter: f32,
    member_tiles: &[(Option<egui::TextureHandle>, String)],
    total_members: usize,
    fallback_seed: &str,
) -> egui::Response {
    let (rect, response) = ui.allocate_exact_size(Vec2::splat(diameter), Sense::click());
    let overflow_label = format_collage_overflow_label(total_members, member_tiles.len());
    let avatar_limit = if overflow_label.is_some() { 3 } else { 4 };
    let tiles = &member_tiles[..member_tiles.len().min(avatar_limit)];

    if tiles.is_empty() {
        paint_circular_avatar_core(ui, rect, diameter, None, fallback_seed);
        return response;
    }
    if tiles.len() == 1 && overflow_label.is_none() {
        paint_circular_avatar_core(ui, rect, diameter, tiles[0].0.as_ref(), &tiles[0].1);
        return response;
    }

    let center = rect.center();
    let ring_color = ui.visuals().panel_fill;
    ui.painter()
        .circle_filled(center, diameter * 0.5, ui.visuals().faint_bg_color);

    let total_slots = tiles.len() + usize::from(overflow_label.is_some());
    let (sub_d, offsets): (f32, &[(f32, f32)]) = match total_slots {
        2 => (
            diameter * 0.58,
            &[(-0.19, -0.11), (0.19, 0.11)],
        ),
        3 => (
            diameter * 0.50,
            &[(0.0, -0.21), (-0.21, 0.17), (0.21, 0.17)],
        ),
        _ => (
            diameter * 0.45,
            &[(-0.22, -0.22), (0.22, -0.22), (-0.22, 0.22), (0.22, 0.22)],
        ),
    };

    for ((tex, name), &(ox, oy)) in tiles.iter().zip(offsets.iter()) {
        let sub_center = pos2(center.x + ox * diameter, center.y + oy * diameter);
        let sub_rect = Rect::from_center_size(sub_center, Vec2::splat(sub_d));
        paint_circular_avatar_core(ui, sub_rect, sub_d, tex.as_ref(), name);
        ui.painter()
            .circle_stroke(sub_center, sub_d * 0.5, Stroke::new(1.25, ring_color));
    }

    if let (Some(label), Some(&(ox, oy))) = (overflow_label, offsets.get(3)) {
        let sub_center = pos2(center.x + ox * diameter, center.y + oy * diameter);
        let badge_bg = ui.visuals().widgets.active.bg_fill;
        let badge_fg = ui.visuals().text_color();
        ui.painter()
            .circle_filled(sub_center, sub_d * 0.5, badge_bg);
        ui.painter()
            .circle_stroke(sub_center, sub_d * 0.5, Stroke::new(1.25, ring_color));
        let font_scale = if label.len() >= 3 { 0.31 } else { 0.36 };
        ui.painter().text(
            sub_center,
            Align2::CENTER_CENTER,
            label,
            FontId::proportional((sub_d * font_scale).max(8.5)),
            badge_fg,
        );
    }

    response
}

pub fn draw_badge_count(ui: &egui::Ui, center_right: Pos2, count: i32, bg: Color32) {
    if count <= 0 {
        return;
    }
    let text = if count > 99 {
        "99+".to_string()
    } else {
        count.to_string()
    };
    let width = if text.len() > 2 {
        26.0
    } else if text.len() == 2 {
        21.0
    } else {
        18.0
    };
    let rect = Rect::from_center_size(
        Pos2::new(center_right.x - width * 0.5, center_right.y),
        Vec2::new(width, 18.0),
    );
    ui.painter()
        .rect_filled(rect, CornerRadius::same(9), bg);
    ui.painter().text(
        rect.center(),
        Align2::CENTER_CENTER,
        text,
        FontId::proportional(theme::scaled_size(11.0)),
        Color32::WHITE,
    );
}

fn deterministic_color(name: &str) -> Color32 {
    let mut hash: usize = 5381;
    for b in name.as_bytes() {
        hash = hash.wrapping_mul(33).wrapping_add(usize::from(*b));
    }
    AVATAR_COLORS[hash % AVATAR_COLORS.len()]
}

pub fn extract_initials(name: &str) -> String {
    let words: Vec<String> = name
        .split_whitespace()
        .map(|w| {
            w.chars()
                .skip_while(|c| !c.is_alphanumeric())
                .take_while(|c| c.is_alphanumeric())
                .collect::<String>()
        })
        .filter(|w| !w.is_empty())
        .collect();

    match words.as_slice() {
        [] => "Z".to_string(),
        [single] => single.chars().take(2).collect::<String>().to_uppercase(),
        [first, .., last] => {
            let mut out = String::new();
            if let Some(c) = first.chars().next() {
                out.push(c);
            }
            if let Some(c) = last.chars().next() {
                out.push(c);
            }
            out.to_uppercase()
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn extract_initials_skips_leading_emojis_and_symbols() {
        assert_eq!(extract_initials("🔥 Nguyễn Văn An"), "NA");
        assert_eq!(extract_initials("✨An Nguyễn"), "AN");
        assert_eq!(extract_initials("[Nhóm] Dev Team"), "NT");
        assert_eq!(extract_initials("💖 Linh"), "LI");
        assert_eq!(extract_initials("Đỗ Minh"), "ĐM");
        assert_eq!(extract_initials("🎉✨"), "Z");
        assert_eq!(extract_initials("   "), "Z");
    }

    #[test]
    fn square_center_uv_crops_rectangular_aspects() {
        let sq = square_center_uv(Vec2::new(200.0, 200.0));
        assert_eq!(sq, Rect::from_min_max(pos2(0.0, 0.0), pos2(1.0, 1.0)));

        let wide = square_center_uv(Vec2::new(400.0, 200.0));
        assert!((wide.min.x - 0.25).abs() < 1e-5);
        assert!((wide.max.x - 0.75).abs() < 1e-5);
        assert!((wide.min.y - 0.0).abs() < 1e-5);
        assert!((wide.max.y - 1.0).abs() < 1e-5);

        let tall = square_center_uv(Vec2::new(100.0, 200.0));
        assert!((tall.min.x - 0.0).abs() < 1e-5);
        assert!((tall.max.x - 1.0).abs() < 1e-5);
        assert!((tall.min.y - 0.25).abs() < 1e-5);
        assert!((tall.max.y - 0.75).abs() < 1e-5);
    }

    #[test]
    fn aspect_fill_uv_preserves_aspect_without_distortion() {
        // 1:1 into 1:1 -> full UV
        let one_to_one = aspect_fill_uv(Vec2::new(512.0, 512.0), Vec2::new(64.0, 64.0));
        assert_eq!(one_to_one, Rect::from_min_max(pos2(0.0, 0.0), pos2(1.0, 1.0)));

        // 16:9 texture into 16:9 target -> full UV
        let same_wide = aspect_fill_uv(Vec2::new(1600.0, 900.0), Vec2::new(320.0, 180.0));
        assert_eq!(same_wide, Rect::from_min_max(pos2(0.0, 0.0), pos2(1.0, 1.0)));

        // 16:9 texture into 1:1 target -> horizontal center crop (9/16 visible width)
        let wide_in_square = aspect_fill_uv(Vec2::new(1600.0, 900.0), Vec2::new(100.0, 100.0));
        let expected_pad_x = (1.0 - (9.0 / 16.0)) * 0.5;
        assert!((wide_in_square.min.x - expected_pad_x).abs() < 1e-5);
        assert!((wide_in_square.max.x - (1.0 - expected_pad_x)).abs() < 1e-5);
        assert!((wide_in_square.min.y - 0.0).abs() < 1e-5);
        assert!((wide_in_square.max.y - 1.0).abs() < 1e-5);

        // 9:16 texture into 16:9 target -> vertical center crop ((9/16)/(16/9) = 81/256 visible height)
        let tall_in_wide = aspect_fill_uv(Vec2::new(900.0, 1600.0), Vec2::new(160.0, 90.0));
        let expected_pad_y = (1.0 - (81.0 / 256.0)) * 0.5;
        assert!((tall_in_wide.min.x - 0.0).abs() < 1e-5);
        assert!((tall_in_wide.max.x - 1.0).abs() < 1e-5);
        assert!((tall_in_wide.min.y - expected_pad_y).abs() < 1e-5);
        assert!((tall_in_wide.max.y - (1.0 - expected_pad_y)).abs() < 1e-5);

        // 16:9 texture into 9:16 target -> horizontal center crop (81/256 visible width)
        let wide_in_tall = aspect_fill_uv(Vec2::new(1600.0, 900.0), Vec2::new(90.0, 160.0));
        let expected_pad_x_tall = (1.0 - (81.0 / 256.0)) * 0.5;
        assert!((wide_in_tall.min.x - expected_pad_x_tall).abs() < 1e-5);
        assert!((wide_in_tall.max.x - (1.0 - expected_pad_x_tall)).abs() < 1e-5);
        assert!((wide_in_tall.min.y - 0.0).abs() < 1e-5);
        assert!((wide_in_tall.max.y - 1.0).abs() < 1e-5);

        // Degenerate sizes fallback safely
        assert_eq!(
            aspect_fill_uv(Vec2::new(0.0, 100.0), Vec2::new(50.0, 50.0)),
            Rect::from_min_max(pos2(0.0, 0.0), pos2(1.0, 1.0))
        );
    }

    #[test]
    fn collage_overflow_label_formats_and_clamps_correctly() {
        assert_eq!(format_collage_overflow_label(4, 4), None);
        assert_eq!(format_collage_overflow_label(5, 2), None);
        assert_eq!(format_collage_overflow_label(5, 3), Some("+2".to_string()));
        assert_eq!(format_collage_overflow_label(12, 4), Some("+9".to_string()));
        assert_eq!(format_collage_overflow_label(102, 3), Some("+99".to_string()));
        assert_eq!(format_collage_overflow_label(500, 4), Some("+99".to_string()));
    }

    #[test]
    fn avatar_palette_colors_meet_wcag_aa_for_white_initials() {
        fn channel(v: u8) -> f64 {
            let s = f64::from(v) / 255.0;
            if s <= 0.04045 {
                s / 12.92
            } else {
                ((s + 0.055) / 1.055).powf(2.4)
            }
        }
        for &bg in AVATAR_COLORS {
            let lum = 0.2126 * channel(bg.r()) + 0.7152 * channel(bg.g()) + 0.0722 * channel(bg.b());
            let ratio = 1.05 / (lum + 0.05);
            assert!(
                ratio >= 4.5,
                "avatar color {:?} contrast against white {ratio:.2} < 4.5",
                bg
            );
        }
    }

    #[test]
    fn image_key_for_url_trims_whitespace() {
        assert_eq!(
            image_key_for_url("avt", "  https://example.com/a.jpg\t "),
            "avt:https://example.com/a.jpg"
        );
    }
}
