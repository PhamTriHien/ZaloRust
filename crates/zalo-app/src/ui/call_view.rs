use std::collections::BTreeMap;
use std::time::Duration;

use chrono::Utc;
use egui::{
    Align, Align2, Color32, ColorImage, CornerRadius, CursorIcon, Frame, Id, Label, Layout,
    Margin, Pos2, Rect, Response, Sense, Stroke, StrokeKind, TextureHandle, TextureOptions, Ui,
    Vec2, pos2,
};

use crate::i18n;
use crate::runtime::RuntimeHandle;
use crate::state::{AppState, AuthPhase, UiCommand, VoipCallPhase};
use crate::theme::{self, ZaloPalette};
use crate::ui::{avatar, icons::{self, IconKind}, motion};

#[derive(Clone, Default)]
struct CallVideoTextures {
    last_local_rev: u64,
    last_remote_rev: u64,
    remote_tex: Option<TextureHandle>,
    local_tex: Option<TextureHandle>,
    group_remote_tex: BTreeMap<u32, TextureHandle>,
}

fn textures_slot_id() -> Id {
    Id::unique("zalo_voip_call_textures")
}

pub fn clear_call_textures(ctx: &egui::Context) {
    let id = textures_slot_id();
    if ctx.data(|d| d.get_temp::<CallVideoTextures>(id).is_some()) {
        ctx.data_mut(|d| d.remove_temp::<CallVideoTextures>(id));
    }
}

fn sync_video_texture(
    ctx: &egui::Context,
    name: &str,
    frame: Option<&(u32, u32, Vec<u8>)>,
    slot: &mut Option<TextureHandle>,
) {
    let Some((w, h, rgba)) = frame else {
        *slot = None;
        return;
    };
    let expected = (*w as usize).saturating_mul(*h as usize).saturating_mul(4);
    if *w == 0 || *h == 0 || rgba.len() != expected {
        return;
    }
    let img = ColorImage::from_rgba_unmultiplied([*w as usize, *h as usize], rgba);
    if let Some(tex) = slot.as_mut() {
        tex.set(img, TextureOptions::LINEAR);
    } else {
        *slot = Some(ctx.load_texture(name, img, TextureOptions::LINEAR));
    }
}

fn ensure_call_textures(
    ctx: &egui::Context,
    state: &AppState,
) -> (Option<TextureHandle>, Option<TextureHandle>, Vec<(u32, TextureHandle)>) {
    let id = textures_slot_id();
    let mut cached = ctx
        .data(|d| d.get_temp::<CallVideoTextures>(id))
        .unwrap_or_default();
    let mut dirty = false;
    if cached.last_local_rev != state.voip.local_video_rev {
        let local_frame = if state.voip.camera_enabled {
            state.voip.local_video_frame.as_ref()
        } else {
            None
        };
        sync_video_texture(ctx, "voip_local_video", local_frame, &mut cached.local_tex);
        cached.last_local_rev = state.voip.local_video_rev;
        dirty = true;
    }
    if cached.last_remote_rev != state.voip.remote_video_rev {
        let remote_frame = if state.voip.remote_camera_enabled {
            state.voip.remote_video_frame.as_ref()
        } else {
            None
        };
        sync_video_texture(ctx, "voip_remote_video", remote_frame, &mut cached.remote_tex);
        if state.voip.is_group && state.voip.remote_camera_enabled {
            cached
                .group_remote_tex
                .retain(|ssrc, _| state.voip.remote_group_frames.contains_key(ssrc));
            for (&ssrc, (w, h, rgba)) in &state.voip.remote_group_frames {
                let expected = (*w as usize).saturating_mul(*h as usize).saturating_mul(4);
                if *w == 0 || *h == 0 || rgba.len() != expected {
                    continue;
                }
                let img = ColorImage::from_rgba_unmultiplied([*w as usize, *h as usize], rgba);
                if let Some(tex) = cached.group_remote_tex.get_mut(&ssrc) {
                    tex.set(img, TextureOptions::LINEAR);
                } else {
                    let tex = ctx.load_texture(
                        format!("voip_remote_video_{ssrc}"),
                        img,
                        TextureOptions::LINEAR,
                    );
                    cached.group_remote_tex.insert(ssrc, tex);
                }
            }
        } else {
            cached.group_remote_tex.clear();
        }
        cached.last_remote_rev = state.voip.remote_video_rev;
        dirty = true;
    }
    if dirty {
        ctx.data_mut(|d| d.insert_temp(id, cached.clone()));
    }
    let group_list: Vec<(u32, TextureHandle)> = cached
        .group_remote_tex
        .iter()
        .take(4)
        .map(|(&s, t)| (s, t.clone()))
        .collect();
    (cached.remote_tex, cached.local_tex, group_list)
}

fn is_call_unstable(state: &AppState) -> bool {
    state.voip.status_text.trim() == "Kết nối không ổn định..."
}

fn format_call_status_or_timer(ctx: &egui::Context, state: &AppState, lang: &str) -> String {
    if state.voip.phase == VoipCallPhase::Reconnecting {
        return i18n::tr(lang, "Đang kết nối lại...").to_string();
    }
    if state.voip.phase == VoipCallPhase::Active {
        if is_call_unstable(state) {
            return i18n::tr(lang, "Kết nối không ổn định...").to_string();
        }
        ctx.request_repaint_after(Duration::from_secs(1));
        let secs = state
            .voip
            .connected_at_ms
            .map(|ts| ((Utc::now().timestamp_millis() - ts).max(0) / 1000) as u64)
            .unwrap_or(0);
        return format!("{:02}:{:02}", secs / 60, secs % 60);
    }

    match state.voip.status_text.trim() {
        "Đang gọi..." => i18n::tr(lang, "Đang gọi...").to_string(),
        "Đang gọi nhóm..." => i18n::tr(lang, "Đang gọi nhóm...").to_string(),
        "Đang đổ chuông..." => i18n::tr(lang, "Đang đổ chuông...").to_string(),
        "Đang kết nối..." => i18n::tr(lang, "Đang kết nối...").to_string(),
        "Đang kết nối cuộc gọi..." => i18n::tr(lang, "Đang kết nối cuộc gọi...").to_string(),
        "Đang kết nối lại..." => i18n::tr(lang, "Đang kết nối lại...").to_string(),
        "Kết nối không ổn định..." => i18n::tr(lang, "Kết nối không ổn định...").to_string(),
        "Đang trong cuộc gọi" => i18n::tr(lang, "Đang trong cuộc gọi").to_string(),
        _ => match state.voip.phase {
            VoipCallPhase::OutgoingDialing => {
                if state.voip.is_group {
                    i18n::tr(lang, "Đang gọi nhóm...").to_string()
                } else {
                    i18n::tr(lang, "Đang gọi...").to_string()
                }
            }
            VoipCallPhase::OutgoingRinging => i18n::tr(lang, "Đang đổ chuông...").to_string(),
            VoipCallPhase::Connecting => i18n::tr(lang, "Đang kết nối...").to_string(),
            VoipCallPhase::Reconnecting => i18n::tr(lang, "Đang kết nối lại...").to_string(),
            VoipCallPhase::Active | VoipCallPhase::Idle => {
                i18n::tr(lang, "Đang trong cuộc gọi").to_string()
            }
        },
    }
}

fn aspect_fit_rect(avail: Rect, content_size: Vec2) -> Rect {
    if !content_size.x.is_finite()
        || !content_size.y.is_finite()
        || content_size.x <= 0.0
        || content_size.y <= 0.0
        || avail.width() <= 0.0
        || avail.height() <= 0.0
    {
        return avail;
    }
    let scale = (avail.width() / content_size.x).min(avail.height() / content_size.y);
    let size = Vec2::new(
        (content_size.x * scale).max(1.0),
        (content_size.y * scale).max(1.0),
    );
    Rect::from_center_size(avail.center(), size)
}

fn paint_slash_overlay(painter: &egui::Painter, center: Pos2, size: f32, color: Color32) {
    let half = size * 0.38;
    let stroke_w = (size * 0.095).clamp(1.5, 2.5);
    painter.line_segment(
        [
            pos2(center.x - half, center.y - half),
            pos2(center.x + half, center.y + half),
        ],
        Stroke::new(stroke_w, color),
    );
}

fn paint_hangup_handset(painter: &egui::Painter, center: Pos2, size: f32, color: Color32) {
    let s = size / 24.0;
    let w = (2.2 * s).clamp(1.6, 2.8);
    let p = |x: f32, y: f32| pos2(center.x + x * s, center.y + y * s);
    let arc_pts = [
        p(-8.2, 1.4),
        p(-5.6, -1.2),
        p(-1.8, -2.2),
        p(1.8, -2.2),
        p(5.6, -1.2),
        p(8.2, 1.4),
    ];
    painter.add(egui::Shape::line(arc_pts.to_vec(), Stroke::new(w, color)));
    painter.rect_filled(
        Rect::from_center_size(p(-6.4, 2.2), Vec2::new(4.2 * s, 2.8 * s)),
        CornerRadius::same(2),
        color,
    );
    painter.rect_filled(
        Rect::from_center_size(p(6.4, 2.2), Vec2::new(4.2 * s, 2.8 * s)),
        CornerRadius::same(2),
        color,
    );
}

#[allow(clippy::too_many_arguments)]
fn draw_circle_control_btn(
    ui: &mut Ui,
    size: Vec2,
    icon_size: f32,
    icon: Option<IconKind>,
    slash: bool,
    is_hangup: bool,
    fg_color: Color32,
    bg_normal: Color32,
    bg_hover: Color32,
    tooltip: &str,
) -> Response {
    let (rect, mut resp) = ui.allocate_exact_size(size, Sense::click());
    if ui.is_rect_visible(rect) {
        let ctx = ui.ctx();
        let hov = motion::hover_t(ctx, resp.id, resp.hovered());
        let prs = motion::press_t(ctx, resp.id, resp.is_pointer_button_down_on());
        let bg = motion::lerp_color(bg_normal, bg_hover, hov);
        let draw_rect = motion::scale_rect_center(rect, 1.0 - prs * 0.06);
        let radius = (draw_rect.width().min(draw_rect.height()) * 0.5).round();
        let painter = ui.painter();
        painter.rect_filled(draw_rect, CornerRadius::same(radius.clamp(1.0, 255.0) as u8), bg);
        motion::paint_click_ripple(ui, &resp, draw_rect, radius, fg_color);
        if is_hangup {
            paint_hangup_handset(painter, draw_rect.center(), icon_size, fg_color);
        } else if let Some(kind) = icon {
            icons::paint_icon(painter, draw_rect.center(), icon_size, kind, fg_color);
            if slash {
                paint_slash_overlay(painter, draw_rect.center(), icon_size, fg_color);
            }
        }
        if resp.has_focus() {
            painter.rect_stroke(
                rect.expand(1.5),
                CornerRadius::same((radius + 1.5).clamp(1.0, 255.0) as u8),
                Stroke::new(2.0, ui.visuals().selection.bg_fill),
                StrokeKind::Outside,
            );
        }
    }
    resp = resp.on_hover_cursor(CursorIcon::PointingHand);
    if !tooltip.is_empty() {
        resp = resp.on_hover_text(tooltip);
    }
    resp
}

pub fn draw_active_call_overlay(
    ctx: &egui::Context,
    state: &mut AppState,
    runtime: &RuntimeHandle,
    pal: &ZaloPalette,
) {
    if state.auth_phase != AuthPhase::Authenticated || !state.voip.in_call {
        clear_call_textures(ctx);
        return;
    }

    let lang = state.settings.ui_language.clone();
    let status_or_timer = format_call_status_or_timer(ctx, state, &lang);
    let display_name = {
        let trimmed = state.voip.peer_name.trim();
        if trimmed.is_empty() {
            if state.voip.is_group {
                i18n::tr(&lang, "Nhóm").to_string()
            } else {
                i18n::tr(&lang, "Cuộc gọi").to_string()
            }
        } else {
            trimmed.to_string()
        }
    };

    if state.voip.minimized {
        draw_minimized_pill(
            ctx,
            state,
            runtime,
            pal,
            &lang,
            &display_name,
            &status_or_timer,
        );
    } else {
        let (remote_tex, local_tex, group_remote_tex) = ensure_call_textures(ctx, state);
        draw_expanded_window(
            ctx,
            state,
            runtime,
            pal,
            &lang,
            &display_name,
            &status_or_timer,
            remote_tex.as_ref(),
            local_tex.as_ref(),
            &group_remote_tex,
        );
    }
}

fn draw_minimized_pill(
    ctx: &egui::Context,
    state: &mut AppState,
    runtime: &RuntimeHandle,
    pal: &ZaloPalette,
    lang: &str,
    display_name: &str,
    status_or_timer: &str,
) {
    let surface_bg = Color32::from_rgba_unmultiplied(24, 28, 36, 242);
    let border_col = Color32::from_rgba_unmultiplied(255, 255, 255, 34);
    let ctrl_bg = Color32::from_rgba_unmultiplied(255, 255, 255, 24);
    let ctrl_hover = Color32::from_rgba_unmultiplied(255, 255, 255, 44);
    let muted_bg = Color32::from_rgba_unmultiplied(220, 38, 38, 220);
    let muted_hover = Color32::from_rgba_unmultiplied(239, 68, 68, 245);

    egui::Area::new(Id::unique("zalo_active_call_pill"))
        .order(egui::Order::Foreground)
        .interactable(true)
        .fade_in(false)
        .anchor(Align2::CENTER_TOP, Vec2::new(0.0, 14.0))
        .show(ctx, |ui| {
            Frame::new()
                .fill(surface_bg)
                .corner_radius(CornerRadius::same(24))
                .inner_margin(Margin::symmetric(14, 7))
                .stroke(Stroke::new(1.0, border_col))
                .shadow(theme::popover_shadow(true))
                .show(ui, |ui| {
                    ui.set_max_width((ctx.content_rect().width() - 32.0).clamp(240.0, 480.0));
                    ui.horizontal(|ui| {
                        ui.spacing_mut().item_spacing.x = 10.0;
                        let (dot_rect, _) = ui.allocate_exact_size(Vec2::splat(10.0), Sense::hover());
                        let dot_color = if state.voip.phase == VoipCallPhase::Active
                            && !is_call_unstable(state)
                        {
                            pal.online_green
                        } else {
                            pal.pin_amber
                        };
                        ui.painter().circle_filled(dot_rect.center(), 4.5, dot_color);

                        ui.scope(|ui| {
                            ui.set_max_width(180.0);
                            ui.add(
                                Label::new(theme::semibold(display_name, 13.0, Color32::WHITE))
                                    .selectable(false)
                                    .truncate(),
                            );
                        });
                        ui.label(theme::regular(
                            status_or_timer,
                            12.5,
                            Color32::from_rgb(0xA3, 0xE6, 0x35),
                        ));
                        ui.add_space(4.0);

                        let mic_muted = state.voip.mic_muted;
                        let mic_tip = if mic_muted {
                            i18n::tr(lang, "Bật mic")
                        } else {
                            i18n::tr(lang, "Tắt mic")
                        };
                        if draw_circle_control_btn(
                            ui,
                            Vec2::splat(30.0),
                            15.0,
                            Some(IconKind::Mic),
                            mic_muted,
                            false,
                            Color32::WHITE,
                            if mic_muted { muted_bg } else { ctrl_bg },
                            if mic_muted { muted_hover } else { ctrl_hover },
                            mic_tip,
                        )
                        .clicked()
                        {
                            runtime.send(UiCommand::ToggleCallMicMute);
                        }

                        if draw_circle_control_btn(
                            ui,
                            Vec2::splat(30.0),
                            15.0,
                            Some(IconKind::PopOut),
                            false,
                            false,
                            Color32::WHITE,
                            ctrl_bg,
                            ctrl_hover,
                            i18n::tr(lang, "Mở rộng cuộc gọi"),
                        )
                        .clicked()
                        {
                            state.voip.minimized = false;
                        }

                        if draw_circle_control_btn(
                            ui,
                            Vec2::splat(30.0),
                            16.0,
                            None,
                            false,
                            true,
                            Color32::WHITE,
                            pal.danger_btn_bg,
                            Color32::from_rgb(0xEF, 0x44, 0x44),
                            i18n::tr(lang, "Kết thúc cuộc gọi"),
                        )
                        .clicked()
                        {
                            runtime.send(UiCommand::EndActiveCall);
                        }
                    });
                });
        });
}

#[allow(clippy::too_many_arguments)]
fn draw_expanded_window(
    ctx: &egui::Context,
    state: &mut AppState,
    runtime: &RuntimeHandle,
    pal: &ZaloPalette,
    lang: &str,
    display_name: &str,
    status_or_timer: &str,
    remote_tex: Option<&TextureHandle>,
    local_tex: Option<&TextureHandle>,
    group_remote_tex: &[(u32, TextureHandle)],
) {
    let vp = ctx.content_rect();
    let is_video_layout =
        state.voip.is_video || state.voip.camera_enabled || state.voip.remote_camera_enabled;
    let base_size = if is_video_layout {
        Vec2::new(760.0, 520.0)
    } else {
        Vec2::new(540.0, 400.0)
    };
    let max_w = (vp.width() - 32.0).max(280.0);
    let max_h = (vp.height() - 32.0).max(240.0);
    let win_size = Vec2::new(base_size.x.min(max_w), base_size.y.min(max_h));

    let card_bg = Color32::from_rgb(0x14, 0x18, 0x20);
    let stage_bg = Color32::from_rgb(0x0D, 0x10, 0x16);
    let border_col = Color32::from_rgba_unmultiplied(255, 255, 255, 30);
    let ctrl_bg = Color32::from_rgba_unmultiplied(255, 255, 255, 26);
    let ctrl_hover = Color32::from_rgba_unmultiplied(255, 255, 255, 48);
    let off_bg = Color32::from_rgba_unmultiplied(220, 38, 38, 220);
    let off_hover = Color32::from_rgba_unmultiplied(239, 68, 68, 245);

    let peer_avatar = state.voip.peer_avatar.clone();
    let mic_muted = state.voip.mic_muted;
    let speaker_muted = state.voip.speaker_muted;
    let camera_enabled = state.voip.camera_enabled;
    let local_mic_level = state.voip.local_mic_level.clamp(0.0, 1.0);
    let remote_audio_level = state.voip.remote_audio_level.clamp(0.0, 1.0);
    let single_remote_tex = remote_tex.or_else(|| group_remote_tex.first().map(|(_, t)| t));
    let show_group_grid =
        state.voip.is_group && state.voip.remote_camera_enabled && group_remote_tex.len() > 1;
    let show_remote_video = single_remote_tex.is_some() && state.voip.remote_camera_enabled;

    if remote_audio_level > 0.02 || local_mic_level > 0.02 {
        ctx.request_repaint_after(Duration::from_millis(80));
    }

    egui::Area::new(Id::unique("zalo_active_call_window"))
        .order(egui::Order::Foreground)
        .interactable(true)
        .fade_in(false)
        .anchor(Align2::CENTER_CENTER, Vec2::ZERO)
        .show(ctx, |ui| {
            Frame::new()
                .fill(card_bg)
                .corner_radius(CornerRadius::same(18))
                .stroke(Stroke::new(1.0, border_col))
                .shadow(theme::modal_shadow(true))
                .inner_margin(Margin::same(16))
                .show(ui, |ui| {
                    let inner_size = win_size - Vec2::splat(32.0);
                    ui.set_min_size(inner_size);
                    ui.set_max_size(inner_size);
                    let content_rect =
                        Rect::from_min_size(ui.available_rect_before_wrap().min, inner_size);
                    ui.allocate_space(inner_size);

                    // Top bar
                    let top_h = 34.0;
                    let top_rect = Rect::from_min_size(
                        content_rect.min,
                        Vec2::new(content_rect.width(), top_h),
                    );
                    ui.scope_builder(egui::UiBuilder::new().max_rect(top_rect), |ui| {
                        ui.allocate_ui_with_layout(
                            top_rect.size(),
                            Layout::right_to_left(Align::Center),
                            |ui| {
                                if draw_circle_control_btn(
                                    ui,
                                    Vec2::splat(30.0),
                                    14.0,
                                    Some(IconKind::Minus),
                                    false,
                                    false,
                                    Color32::WHITE,
                                    ctrl_bg,
                                    ctrl_hover,
                                    i18n::tr(lang, "Thu nhỏ cuộc gọi"),
                                )
                                .clicked()
                                {
                                    state.voip.minimized = true;
                                }

                                let left_w = (ui.available_width() - 8.0).max(80.0);
                                ui.allocate_ui_with_layout(
                                    Vec2::new(left_w, top_h),
                                    Layout::left_to_right(Align::Center),
                                    |ui| {
                                        ui.spacing_mut().item_spacing.x = 10.0;
                                        let (dot_rect, _) =
                                            ui.allocate_exact_size(Vec2::splat(10.0), Sense::hover());
                                        ui.painter().circle_filled(
                                            dot_rect.center(),
                                            4.5,
                                            if state.voip.phase == VoipCallPhase::Active
                                                && !is_call_unstable(state)
                                            {
                                                pal.online_green
                                            } else {
                                                pal.pin_amber
                                            },
                                        );
                                        ui.add(
                                            Label::new(theme::semibold(
                                                display_name,
                                                15.0,
                                                Color32::WHITE,
                                            ))
                                            .selectable(false)
                                            .truncate(),
                                        );
                                        ui.label(theme::regular(
                                            status_or_timer,
                                            13.0,
                                            Color32::from_rgb(0x9C, 0xA3, 0xAF),
                                        ));
                                    },
                                );
                            },
                        );
                    });

                    // Main stage
                    let controls_h = 72.0;
                    let stage_top = top_rect.bottom() + 10.0;
                    let stage_bottom = (content_rect.bottom() - controls_h).max(stage_top + 120.0);
                    let stage_rect = Rect::from_min_max(
                        pos2(content_rect.left(), stage_top),
                        pos2(content_rect.right(), stage_bottom),
                    );
                    ui.painter()
                        .rect_filled(stage_rect, CornerRadius::same(14), stage_bg);

                    ui.scope_builder(egui::UiBuilder::new().max_rect(stage_rect), |ui| {
                        if show_group_grid {
                            let gap = 6.0;
                            let inner = stage_rect.shrink(6.0);
                            let count = group_remote_tex.len().min(4);
                            let (cols, rows) = if count <= 2 { (2, 1) } else { (2, 2) };
                            let tile_w = ((inner.width() - gap * (cols - 1) as f32) / cols as f32)
                                .max(1.0);
                            let tile_h = ((inner.height() - gap * (rows - 1) as f32) / rows as f32)
                                .max(1.0);
                            for (idx, (_, tex)) in group_remote_tex.iter().take(4).enumerate() {
                                let col = (idx % cols) as f32;
                                let row = (idx / cols) as f32;
                                let tile_rect = Rect::from_min_size(
                                    pos2(
                                        inner.left() + col * (tile_w + gap),
                                        inner.top() + row * (tile_h + gap),
                                    ),
                                    Vec2::new(tile_w, tile_h),
                                );
                                ui.painter().rect_filled(
                                    tile_rect,
                                    CornerRadius::same(10),
                                    Color32::from_rgb(0x16, 0x1A, 0x22),
                                );
                                let fit = aspect_fit_rect(tile_rect.shrink(2.0), tex.size_vec2());
                                egui::Image::new(tex)
                                    .corner_radius(CornerRadius::same(10))
                                    .paint_at(ui, fit);
                            }
                        } else if show_remote_video && let Some(tex) = single_remote_tex {
                            let fit = aspect_fit_rect(stage_rect.shrink(4.0), tex.size_vec2());
                            egui::Image::new(tex)
                                .corner_radius(CornerRadius::same(12))
                                .paint_at(ui, fit);
                        } else {
                            ui.allocate_ui_with_layout(
                                stage_rect.size(),
                                Layout::top_down(Align::Center),
                                |ui| {
                                    let avatar_size = 112.0;
                                    let block_h = avatar_size + 60.0;
                                    let top_pad = ((stage_rect.height() - block_h) * 0.45).max(16.0);
                                    ui.add_space(top_pad);

                                    let ring_alpha = if remote_audio_level > 0.02 {
                                        (remote_audio_level * 210.0).clamp(36.0, 210.0) as u8
                                    } else {
                                        0
                                    };
                                    let avt_resp = avatar::draw_avatar_static_on(
                                        ui,
                                        state,
                                        runtime,
                                        pal,
                                        &peer_avatar,
                                        display_name,
                                        avatar_size,
                                        state.voip.phase == VoipCallPhase::Active,
                                        false,
                                        stage_bg,
                                    );
                                    if ring_alpha > 0 {
                                        let pulse_r = avatar_size * 0.5 + 4.0 + remote_audio_level * 14.0;
                                        ui.painter().circle_stroke(
                                            avt_resp.rect.center(),
                                            pulse_r,
                                            Stroke::new(
                                                2.5,
                                                Color32::from_rgba_unmultiplied(
                                                    0x37,
                                                    0xB3,
                                                    0x61,
                                                    ring_alpha,
                                                ),
                                            ),
                                        );
                                    }
                                    ui.add_space(14.0);
                                    ui.add(
                                        Label::new(theme::semibold(
                                            display_name,
                                            17.0,
                                            Color32::WHITE,
                                        ))
                                        .selectable(false)
                                        .truncate(),
                                    );
                                    ui.add_space(4.0);
                                    ui.label(theme::regular(
                                        status_or_timer,
                                        13.5,
                                        Color32::from_rgb(0x9C, 0xA3, 0xAF),
                                    ));
                                },
                            );
                        }

                        if camera_enabled {
                            let pip_w = (stage_rect.width() * 0.24).clamp(132.0, 168.0);
                            let pip_h = (pip_w * (112.0 / 168.0)).round();
                            let pip_rect = Rect::from_min_size(
                                pos2(
                                    stage_rect.right() - pip_w - 14.0,
                                    stage_rect.bottom() - pip_h - 14.0,
                                ),
                                Vec2::new(pip_w, pip_h),
                            );
                            ui.painter().rect_filled(
                                pip_rect,
                                CornerRadius::same(10),
                                Color32::from_rgb(0x1E, 0x24, 0x30),
                            );
                            if let Some(tex) = local_tex {
                                let fill_uv = avatar::aspect_fill_uv(tex.size_vec2(), pip_rect.size());
                                let mirrored_uv = Rect::from_min_max(
                                    pos2(fill_uv.max.x, fill_uv.min.y),
                                    pos2(fill_uv.min.x, fill_uv.max.y),
                                );
                                egui::Image::new(tex)
                                    .uv(mirrored_uv)
                                    .corner_radius(CornerRadius::same(10))
                                    .paint_at(ui, pip_rect);
                            } else {
                                icons::paint_icon(
                                    ui.painter(),
                                    pip_rect.center(),
                                    24.0,
                                    IconKind::VideoPlay,
                                    Color32::from_rgb(0x9C, 0xA3, 0xAF),
                                );
                            }
                            ui.painter().rect_stroke(
                                pip_rect,
                                CornerRadius::same(10),
                                Stroke::new(1.2, Color32::from_rgba_unmultiplied(255, 255, 255, 65)),
                                StrokeKind::Inside,
                            );
                        }
                    });

                    // Bottom centered floating control bar
                    let controls_rect = Rect::from_min_max(
                        pos2(content_rect.left(), stage_rect.bottom() + 8.0),
                        content_rect.max,
                    );
                    ui.scope_builder(egui::UiBuilder::new().max_rect(controls_rect), |ui| {
                        ui.with_layout(Layout::top_down(Align::Center), |ui| {
                            ui.add_space(2.0);
                            Frame::new()
                                .fill(Color32::from_rgba_unmultiplied(28, 33, 43, 240))
                                .corner_radius(CornerRadius::same(28))
                                .inner_margin(Margin::symmetric(14, 7))
                                .stroke(Stroke::new(1.0, border_col))
                                .show(ui, |ui| {
                                    ui.horizontal(|ui| {
                                        ui.spacing_mut().item_spacing.x = 12.0;

                                        let mic_tip = if mic_muted {
                                            i18n::tr(lang, "Bật mic")
                                        } else {
                                            i18n::tr(lang, "Tắt mic")
                                        };
                                        let mic_resp = draw_circle_control_btn(
                                            ui,
                                            Vec2::splat(42.0),
                                            19.0,
                                            Some(IconKind::Mic),
                                            mic_muted,
                                            false,
                                            Color32::WHITE,
                                            if mic_muted { off_bg } else { ctrl_bg },
                                            if mic_muted { off_hover } else { ctrl_hover },
                                            mic_tip,
                                        );
                                        if !mic_muted && local_mic_level > 0.03 {
                                            let dot_pos = pos2(
                                                mic_resp.rect.right() - 6.0,
                                                mic_resp.rect.top() + 6.0,
                                            );
                                            let r = 2.5 + local_mic_level * 2.0;
                                            ui.painter().circle_filled(dot_pos, r, pal.online_green);
                                        }
                                        if mic_resp.clicked() {
                                            runtime.send(UiCommand::ToggleCallMicMute);
                                        }

                                        let cam_tip = if camera_enabled {
                                            i18n::tr(lang, "Tắt camera")
                                        } else {
                                            i18n::tr(lang, "Bật camera")
                                        };
                                        if draw_circle_control_btn(
                                            ui,
                                            Vec2::splat(42.0),
                                            19.0,
                                            Some(IconKind::VideoPlay),
                                            !camera_enabled,
                                            false,
                                            Color32::WHITE,
                                            if camera_enabled { pal.primary_btn_bg } else { ctrl_bg },
                                            if camera_enabled { pal.accent_blue_hover } else { ctrl_hover },
                                            cam_tip,
                                        )
                                        .clicked()
                                        {
                                            runtime.send(UiCommand::ToggleCallCamera);
                                        }

                                        let spk_tip = if speaker_muted {
                                            i18n::tr(lang, "Bật loa")
                                        } else {
                                            i18n::tr(lang, "Tắt loa")
                                        };
                                        if draw_circle_control_btn(
                                            ui,
                                            Vec2::splat(42.0),
                                            19.0,
                                            Some(if speaker_muted {
                                                IconKind::VolumeOff
                                            } else {
                                                IconKind::VolumeOn
                                            }),
                                            false,
                                            false,
                                            Color32::WHITE,
                                            if speaker_muted { off_bg } else { ctrl_bg },
                                            if speaker_muted { off_hover } else { ctrl_hover },
                                            spk_tip,
                                        )
                                        .clicked()
                                        {
                                            runtime.send(UiCommand::ToggleCallSpeakerMute);
                                        }

                                        if draw_circle_control_btn(
                                            ui,
                                            Vec2::splat(44.0),
                                            20.0,
                                            None,
                                            false,
                                            true,
                                            Color32::WHITE,
                                            pal.danger_btn_bg,
                                            Color32::from_rgb(0xEF, 0x44, 0x44),
                                            i18n::tr(lang, "Kết thúc cuộc gọi"),
                                        )
                                        .clicked()
                                        {
                                            runtime.send(UiCommand::EndActiveCall);
                                        }
                                    });
                                });
                        });
                    });
                });
        });
}
