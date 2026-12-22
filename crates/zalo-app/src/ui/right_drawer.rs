use std::collections::hash_map::DefaultHasher;
use std::collections::{HashMap, HashSet};
use std::hash::{Hash, Hasher};
use std::sync::Arc;

use chrono::{Local, NaiveDate, TimeZone, Utc};
use egui::{
    Align, Align2, Button, Color32, CornerRadius, CursorIcon, FontId, Frame, Label, Layout,
    Margin, Popup, Pos2, Rect, RichText, ScrollArea, Sense, Stroke, StrokeKind,
    TextEdit, UiBuilder, Vec2,
};
use zalo_proto::models::{GroupInfoPendingApprove, MuteDuration, ThreadType};
use zalo_store::{DbGroup, DbMediaStoreItem, DbMessage, fold_vietnamese};

use crate::i18n::tr;
use crate::runtime::RuntimeHandle;
use crate::state::{
    AppState, AttachmentRenderKind, ConfirmAction, GroupMgmtTab, LightboxGalleryItem, ModalKind,
    NavTab, ParsedMessageAttachment, RightDrawerMediaTab, StatusBadgeTone, ThreadKey, UiCommand,
    UserPresenceStatus, VideoPlayerState, extract_first_url, format_board_topic_summary,
    format_file_size, format_last_online_i18n, format_short_time, format_user_presence_label,
    parse_message_attachment, pinned_topic_jump_ids,
};
use crate::theme::{self, ZaloPalette};
use crate::ui::avatar;
use crate::ui::icons::{self, IconKind};
use crate::ui::motion;

const DRAWER_WIDTH: f32 = 344.0;
const HEADER_HEIGHT: f32 = 64.0;
const H_PAD: f32 = 16.0;

pub(crate) const TTL_OPTIONS: &[(i64, &str)] = &[
    (0, "Tắt"),
    (3_600_000, "1 giờ"),
    (86_400_000, "1 ngày"),
    (7 * 86_400_000, "7 ngày"),
    (14 * 86_400_000, "14 ngày"),
    (30 * 86_400_000, "30 ngày"),
];

pub(crate) fn format_ttl_label(ttl_ms: i64) -> &'static str {
    match ttl_ms {
        t if t <= 0 => "Tắt",
        3_600_000 => "1 giờ",
        86_400_000 => "1 ngày",
        604_800_000 => "7 ngày",
        1_209_600_000 => "14 ngày",
        2_592_000_000 => "30 ngày",
        t if t < 3_600_000 => "Dưới 1 giờ",
        t if t < 86_400_000 => "Theo giờ",
        _ => "Đang bật",
    }
}

#[derive(Clone)]
pub(crate) struct SharedMediaItem {
    pub title: String,
    pub thumb_url: String,
    pub full_url: String,
    pub is_video: bool,
    pub duration: i64,
    pub msg_id: Option<String>,
    pub ts: i64,
    pub uid_from: String,
    pub store_item_id: Option<String>,
    pub store_media_type: Option<String>,
}

#[derive(Clone)]
pub(crate) struct SharedFileItem {
    pub name: String,
    pub url: String,
    pub size: u64,
    pub file_ext: String,
    pub msg_id: Option<String>,
    pub ts: i64,
    pub uid_from: String,
    pub store_item_id: Option<String>,
    pub store_media_type: Option<String>,
}

#[derive(Clone)]
pub(crate) struct SharedLinkItem {
    pub title: String,
    pub url: String,
    pub msg_id: Option<String>,
    pub ts: i64,
    pub uid_from: String,
    pub store_item_id: Option<String>,
    pub store_media_type: Option<String>,
}

struct ThreadMeta {
    title: String,
    avatar_url: String,
    is_pinned: bool,
    is_muted: bool,
    is_hidden: bool,
    auto_delete_ttl: i64,
    is_cloud: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
enum BoardSubTab {
    #[default]
    Notes,
    Reminders,
    Polls,
    Pinned,
}

pub fn draw(ui: &mut egui::Ui, state: &mut AppState, runtime: &RuntimeHandle) {
    draw_animated(ui, state, runtime, 1.0);
}

pub fn draw_animated(
    ui: &mut egui::Ui,
    state: &mut AppState,
    runtime: &RuntimeHandle,
    open_t: f32,
) {
    let t = if open_t.is_finite() {
        open_t.clamp(0.0, 1.0)
    } else {
        1.0
    };
    let pal = theme::resolve_palette(
        state.theme,
        state.settings.accent_preset,
        state.settings.high_contrast_override,
    );
    let Some(thread) = state.selected_thread.clone() else {
        return;
    };

    if thread.thread_type != ThreadType::Group && state.drawer_open_board_requested {
        state.drawer_open_board_requested = false;
    }

    let meta = resolve_thread_meta(state, &thread);
    ensure_drawer_initial_loads(ui.ctx(), state, runtime, &thread, meta.is_cloud);
    let glass = theme::is_glass_theme(state.theme);

    egui::Panel::right("right_drawer")
        .resizable(false)
        .exact_size((DRAWER_WIDTH * t).round().max(1.0))
        .show_separator_line(false)
        .frame(
            Frame::new()
                .fill(pal.sidebar_bg)
                .inner_margin(Margin::same(0)),
        )
        .show(ui, |ui| {
            let panel_rect = ui.max_rect();
            let content_rect = Rect::from_min_size(
                panel_rect.min,
                Vec2::new(DRAWER_WIDTH, panel_rect.height()),
            );
            let mut content_ui = ui.new_child(
                UiBuilder::new()
                    .max_rect(content_rect)
                    .layout(Layout::top_down(Align::Min)),
            );
            content_ui.set_clip_rect(panel_rect.intersect(ui.clip_rect()));
            if t < 0.999 {
                content_ui.multiply_opacity(t.clamp(0.15, 1.0));
            }
            content_ui.spacing_mut().item_spacing = Vec2::ZERO;

            draw_drawer_header(&mut content_ui, state, runtime, &pal, &thread);

            ScrollArea::vertical()
                .id_salt(("right_drawer_scroll", &thread.thread_id, thread.db_type()))
                .auto_shrink([false, false])
                .show(&mut content_ui, |ui| {
                    ui.spacing_mut().item_spacing = egui::vec2(8.0, 6.0);
                    draw_profile_summary(ui, state, runtime, &pal, &thread, &meta);
                    draw_section_gap(ui, &pal, glass);

                    if thread.thread_type == ThreadType::Group {
                        draw_group_board_section(ui, state, runtime, &pal, &thread);
                        draw_section_gap(ui, &pal, glass);
                        draw_group_section(ui, state, runtime, &pal, &thread);
                        draw_section_gap(ui, &pal, glass);
                        draw_group_link_section(ui, state, runtime, &pal, &thread);
                        draw_section_gap(ui, &pal, glass);
                    } else if !meta.is_cloud {
                        draw_peer_details_section(ui, state, runtime, &pal, &thread);
                        draw_section_gap(ui, &pal, glass);
                    }

                    draw_shared_media_section(ui, state, runtime, &pal, &thread, meta.is_cloud);
                    draw_section_gap(ui, &pal, glass);
                    draw_starred_shortcut_section(ui, state, runtime, &pal, &thread);
                    draw_section_gap(ui, &pal, glass);
                    draw_privacy_and_safety_section(ui, state, runtime, &pal, &thread, &meta);
                    draw_section_gap(ui, &pal, glass);
                    draw_danger_actions(ui, state, &pal, &thread, meta.is_cloud);
                    ui.add_space(16.0);
                });

            ui.painter().vline(
                panel_rect.left() + 0.5,
                panel_rect.y_range(),
                Stroke::new(1.0, pal.divider),
            );
        });
}

fn drawer_group_members_page_id(group_id: &str) -> egui::Id {
    egui::Id::unique(("drawer_group_members_page", group_id))
}

#[derive(Clone, Default)]
struct DrawerGroupMembersPageState {
    page: i32,
    last_loaded_count: usize,
    pending: bool,
    req_ms: i64,
}

impl DrawerGroupMembersPageState {
    fn reset() -> Self {
        Self {
            page: 1,
            last_loaded_count: 0,
            pending: false,
            req_ms: 0,
        }
    }
}

fn ensure_drawer_initial_loads(
    ctx: &egui::Context,
    state: &AppState,
    runtime: &RuntimeHandle,
    thread: &ThreadKey,
    is_cloud: bool,
) {
    let now_ms = Utc::now().timestamp_millis();
    let tmap_key = AppState::thread_map_key(&thread.thread_id, thread.thread_type);
    let frame_nr = ctx.cumulative_frame_nr();
    let grp_refresh_id = egui::Id::unique("drawer_group_refresh_state");
    let (last_gid, last_frame) = ctx
        .data(|d| d.get_temp::<(String, u64)>(grp_refresh_id).unwrap_or_default());
    let drawer_reopened = last_frame == 0 || frame_nr > last_frame.saturating_add(1);

    if thread.thread_type == ThreadType::Group {
        if last_gid != thread.thread_id || drawer_reopened {
            if !last_gid.is_empty() && last_gid != thread.thread_id {
                ctx.data_mut(|d| {
                    d.insert_temp(
                        drawer_group_members_page_id(&last_gid),
                        DrawerGroupMembersPageState::reset(),
                    );
                });
            }
            ctx.data_mut(|d| {
                d.insert_temp(
                    drawer_group_members_page_id(&thread.thread_id),
                    DrawerGroupMembersPageState::reset(),
                );
            });
            runtime.send(UiCommand::RefreshGroupInfo(thread.thread_id.clone()));
        }
        ctx.data_mut(|d| d.insert_temp(grp_refresh_id, (thread.thread_id.clone(), frame_nr)));
    } else {
        if !last_gid.is_empty() {
            ctx.data_mut(|d| {
                d.insert_temp(
                    drawer_group_members_page_id(&last_gid),
                    DrawerGroupMembersPageState::reset(),
                );
            });
        }
        ctx.data_mut(|d| d.insert_temp(grp_refresh_id, (String::new(), frame_nr)));
    }

    if thread.thread_type == ThreadType::User && !is_cloud {
        let common_ts_id = egui::Id::unique(("drawer_common_groups_ts", &thread.thread_id));
        if !state.common_groups_by_uid.contains_key(&thread.thread_id) {
            let last = ctx.data(|d| d.get_temp::<i64>(common_ts_id).unwrap_or(0));
            if now_ms - last > 45_000 {
                ctx.data_mut(|d| d.insert_temp(common_ts_id, now_ms));
                runtime.send(UiCommand::LoadCommonGroups(thread.thread_id.clone()));
            }
        }
    }

    if !is_cloud {
        let block_share_ts_id = egui::Id::unique("drawer_block_sharing_fetch_ts");
        let last_bs = ctx.data(|d| d.get_temp::<i64>(block_share_ts_id).unwrap_or(0));
        if now_ms - last_bs > 60_000 {
            ctx.data_mut(|d| d.insert_temp(block_share_ts_id, now_ms));
            runtime.send(UiCommand::LoadBlockSharingConvers);
        }

        let tr_fetch_ts_id = egui::Id::unique(("drawer_translate_setting_ts", &tmap_key));
        if !state.translate_settings_by_thread.contains_key(&tmap_key) {
            let last_tr = ctx.data(|d| d.get_temp::<i64>(tr_fetch_ts_id).unwrap_or(0));
            if now_ms - last_tr > 60_000 {
                ctx.data_mut(|d| d.insert_temp(tr_fetch_ts_id, now_ms));
                runtime.send(UiCommand::LoadTranslateSetting(thread.clone()));
            }
        }
    }

    if state.drawer_media_expanded {
        for (tab_tag, tab_kind) in [
            (0u8, RightDrawerMediaTab::Images),
            (1u8, RightDrawerMediaTab::Files),
            (2u8, RightDrawerMediaTab::Links),
            (3u8, RightDrawerMediaTab::Voice),
        ] {
            let media_ts_id = egui::Id::unique(("drawer_media_fetch_ts", &tmap_key, tab_tag));
            let has_tab_items = state.media_store_by_thread.get(&tmap_key).is_some_and(|v| {
                v.iter()
                    .any(|it| media_store_item_matches_tab(&it.media_type, tab_kind))
            });
            if !has_tab_items {
                let last = ctx.data(|d| d.get_temp::<i64>(media_ts_id).unwrap_or(0));
                if now_ms - last > 60_000 {
                    ctx.data_mut(|d| d.insert_temp(media_ts_id, now_ms));
                    runtime.send(UiCommand::FetchMediaStorePage {
                        thread: thread.clone(),
                        media_type: tab_kind,
                        last_id: None,
                    });
                }
            }
        }
    }

    if state.drawer_media_expanded {
        let voice_loaded_id = egui::Id::unique(("drawer_voice_loaded", &tmap_key));
        if !ctx.data(|d| d.get_temp::<bool>(voice_loaded_id).unwrap_or(false)) {
            ctx.data_mut(|d| d.insert_temp(voice_loaded_id, true));
            runtime.send(UiCommand::LoadThreadVoiceItems {
                thread: thread.clone(),
            });
        }
    }
}

pub(crate) fn ensure_group_collage_textures(
    state: &mut AppState,
    runtime: &RuntimeHandle,
    group_id: &str,
) {
    let tiles: Vec<(String, String)> = {
        let Some(group) = state.groups.get(group_id) else {
            return;
        };
        let mut seen: HashSet<&str> = HashSet::with_capacity(4);
        let mut items: Vec<(String, String)> = Vec::with_capacity(4);
        for member in &group.members {
            if !member.uid.is_empty() && seen.insert(member.uid.as_str()) {
                let url = if !member.avatar.is_empty() {
                    member.avatar.as_str()
                } else {
                    state.resolve_avatar_url(&member.uid).unwrap_or("")
                };
                items.push((member.uid.clone(), url.to_string()));
                if items.len() == 4 {
                    break;
                }
            }
        }
        if items.len() < 4 {
            for uid in &group.member_ids {
                if !uid.is_empty() && seen.insert(uid.as_str()) {
                    let url = state.resolve_avatar_url(uid).unwrap_or("");
                    items.push((uid.clone(), url.to_string()));
                    if items.len() == 4 {
                        break;
                    }
                }
            }
        }
        items
    };
    for (_uid, url) in tiles {
        if !url.is_empty() {
            let key = avatar::image_key_for_url("avt", &url);
            let _ = avatar::ensure_image_texture(state, runtime, &key, &url);
        }
    }
}

fn group_setting_parsed(
    group: &zalo_store::DbGroup,
) -> Option<zalo_proto::models::GroupSetting> {
    if group.setting_json.trim().is_empty() {
        return None;
    }
    serde_json::from_str::<zalo_proto::models::GroupSetting>(&group.setting_json).ok()
}

fn group_permissions(state: &AppState, group_id: &str) -> (bool, bool, bool) {
    let Some(group) = state.groups.get(group_id) else {
        return (false, true, true);
    };
    let is_admin = !state.self_uid.is_empty()
        && (group.creator_id == state.self_uid || group.admin_ids.contains(&state.self_uid));
    let setting = group_setting_parsed(group);
    let can_rename = is_admin || setting.as_ref().is_none_or(|s| s.block_name == 0);
    let can_add = is_admin || setting.as_ref().is_none_or(|s| s.add_member_only == 0);
    (is_admin, can_rename, can_add)
}

fn group_board_permissions(state: &AppState, group_id: &str) -> (bool, bool) {
    let Some(group) = state.groups.get(group_id) else {
        return (true, true);
    };
    let is_admin = !state.self_uid.is_empty()
        && (group.creator_id == state.self_uid || group.admin_ids.contains(&state.self_uid));
    let setting = group_setting_parsed(group);
    let can_create_post = is_admin || setting.as_ref().is_none_or(|s| s.lock_create_post == 0);
    let can_create_poll = is_admin || setting.as_ref().is_none_or(|s| s.lock_create_poll == 0);
    (can_create_post, can_create_poll)
}

pub(crate) fn request_block_group_member_confirm(
    ctx: &egui::Context,
    group_id: &str,
    uid: &str,
    name: &str,
) {
    ctx.data_mut(|d| {
        d.insert_temp(
            egui::Id::unique("pending_block_group_member_confirm"),
            Some((group_id.to_string(), uid.to_string(), name.to_string())),
        );
    });
}

fn resolve_thread_meta(state: &AppState, thread: &ThreadKey) -> ThreadMeta {
    let lang = state.settings.ui_language.as_str();
    let is_cloud_uid = thread.thread_type == ThreadType::User
        && !state.send2me_id.is_empty()
        && thread.thread_id == state.send2me_id;

    if let Some(c) = state.current_conversation() {
        let is_cloud = c.is_cloud || is_cloud_uid;
        let title = if is_cloud {
            tr(lang, "Cloud của tôi").to_string()
        } else if thread.thread_type == ThreadType::User {
            state.user_display_label(&thread.thread_id, &c.title)
        } else if !c.title.is_empty() {
            c.title.clone()
        } else {
            format!("{} {}", tr(lang, "Nhóm"), thread.thread_id)
        };
        return ThreadMeta {
            title,
            avatar_url: c.avatar.clone(),
            is_pinned: c.is_pinned,
            is_muted: c.is_muted,
            is_hidden: c.is_hidden,
            auto_delete_ttl: c.auto_delete_ttl,
            is_cloud,
        };
    }

    match thread.thread_type {
        ThreadType::Group => {
            let (title, avatar_url) = state
                .groups
                .get(&thread.thread_id)
                .map(|g| {
                    let name = if g.name.is_empty() {
                        format!("{} {}", tr(lang, "Nhóm"), g.group_id)
                    } else {
                        g.name.clone()
                    };
                    (name, g.avatar.clone())
                })
                .unwrap_or_else(|| (thread.thread_id.clone(), String::new()));
            ThreadMeta {
                title,
                avatar_url,
                is_pinned: false,
                is_muted: false,
                is_hidden: false,
                auto_delete_ttl: 0,
                is_cloud: false,
            }
        }
        ThreadType::User => {
            if is_cloud_uid {
                ThreadMeta {
                    title: tr(lang, "Cloud của tôi").to_string(),
                    avatar_url: String::new(),
                    is_pinned: false,
                    is_muted: false,
                    is_hidden: false,
                    auto_delete_ttl: 0,
                    is_cloud: true,
                }
            } else {
                let title = state.user_display_label(&thread.thread_id, "");
                let avatar_url = state
                    .resolve_avatar_url(&thread.thread_id)
                    .unwrap_or("")
                    .to_string();
                ThreadMeta {
                    title,
                    avatar_url,
                    is_pinned: false,
                    is_muted: false,
                    is_hidden: false,
                    auto_delete_ttl: 0,
                    is_cloud: false,
                }
            }
        }
    }
}

fn draw_drawer_header(
    ui: &mut egui::Ui,
    state: &mut AppState,
    runtime: &RuntimeHandle,
    pal: &ZaloPalette,
    thread: &ThreadKey,
) {
    let lang = state.settings.ui_language.clone();
    let avail_w = ui.available_width();
    let hdr_h = (HEADER_HEIGHT * theme::current_font_scale().max(1.0)).round();
    let (header_rect, _) = ui.allocate_exact_size(Vec2::new(avail_w, hdr_h), Sense::hover());

    if ui.is_rect_visible(header_rect) {
        if !theme::is_glass_theme(state.theme) {
            ui.painter()
                .rect_filled(header_rect, CornerRadius::ZERO, pal.header_bg);
        }
        ui.painter().hline(
            header_rect.x_range(),
            header_rect.bottom() - 0.5,
            Stroke::new(1.0, pal.divider),
        );

        let title = if thread.thread_type == ThreadType::Group {
            tr(&lang, "Thông tin nhóm")
        } else {
            tr(&lang, "Thông tin hội thoại")
        };

        let inner_rect = header_rect.shrink2(Vec2::new(12.0, 0.0));
        let mut hdr_ui = ui.new_child(
            UiBuilder::new()
                .max_rect(inner_rect)
                .layout(Layout::right_to_left(Align::Center)),
        );
        hdr_ui.spacing_mut().item_spacing.x = 4.0;

        let close_tip = tr(&lang, "Đóng");
        let close_resp = icons::icon_button(
            &mut hdr_ui,
            Vec2::splat(32.0),
            15.0,
            IconKind::Close,
            pal.text_secondary,
            Color32::TRANSPARENT,
            pal.hover_bg,
            pal.selected_bg,
            false,
            16.0,
            close_tip,
        );
        close_resp.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Button, true, close_tip));
        if close_resp.clicked() {
            if thread.thread_type == ThreadType::Group {
                ui.ctx().data_mut(|d| {
                    d.insert_temp(
                        drawer_group_members_page_id(&thread.thread_id),
                        DrawerGroupMembersPageState::reset(),
                    );
                    d.insert_temp(
                        egui::Id::unique("drawer_group_refresh_state"),
                        (String::new(), 0u64),
                    );
                });
            }
            state.right_drawer_open = false;
        }

        let popout_tip = tr(&lang, "Mở cửa sổ riêng");
        let popout_resp = icons::icon_button(
            &mut hdr_ui,
            Vec2::splat(32.0),
            15.0,
            IconKind::PopOut,
            pal.text_secondary,
            Color32::TRANSPARENT,
            pal.hover_bg,
            pal.selected_bg,
            false,
            16.0,
            popout_tip,
        );
        popout_resp
            .widget_info(|| egui::WidgetInfo::labeled(egui::Role::Button, true, popout_tip));
        if popout_resp.clicked() {
            runtime.send(UiCommand::OpenPopoutThread(thread.clone()));
        }

        let (title_rect, title_layout) =
            if header_rect.width() >= 340.0 && theme::current_font_scale() <= 1.1 {
                let min_x = header_rect.left() + 88.0;
                let max_x = (header_rect.right() - 88.0).max(min_x + 1.0);
                (
                    Rect::from_min_max(
                        Pos2::new(min_x, header_rect.top()),
                        Pos2::new(max_x, header_rect.bottom()),
                    ),
                    Layout::centered_and_justified(egui::Direction::LeftToRight),
                )
            } else {
                let min_x = header_rect.left() + 16.0;
                let max_x = (header_rect.right() - 88.0)
                    .max(header_rect.left() + 56.0)
                    .max(min_x + 1.0);
                (
                    Rect::from_min_max(
                        Pos2::new(min_x, header_rect.top()),
                        Pos2::new(max_x, header_rect.bottom()),
                    ),
                    Layout::left_to_right(Align::Center),
                )
            };
        let mut title_ui = ui.new_child(
            UiBuilder::new()
                .max_rect(title_rect)
                .layout(title_layout),
        );
        title_ui.add(
            Label::new(theme::semibold(title, 16.0, pal.text_primary))
                .selectable(false)
                .truncate(),
        );
    }
}

fn status_badge_tone_color(pal: &ZaloPalette, tone: StatusBadgeTone) -> Color32 {
    match tone {
        StatusBadgeTone::Accent => pal.accent_blue,
        StatusBadgeTone::Success => pal.online_text,
        StatusBadgeTone::Warning => pal.pin_amber,
        StatusBadgeTone::Danger => pal.danger_red,
        StatusBadgeTone::Muted => pal.text_muted,
    }
}

#[allow(clippy::too_many_arguments)]
fn draw_inline_pill_badge(
    ui: &mut egui::Ui,
    text: &str,
    font_size: f32,
    semibold: bool,
    fg: Color32,
    bg: Color32,
    rounding: u8,
    pad_x: f32,
    pad_y: f32,
) {
    let font = if semibold {
        FontId::new(
            theme::scaled_size(font_size),
            egui::FontFamily::Name(theme::FONT_SEMIBOLD.into()),
        )
    } else {
        FontId::proportional(theme::scaled_size(font_size))
    };
    let galley = ui.painter().layout_no_wrap(text.to_string(), font, fg);
    let (rect, _) = ui.allocate_exact_size(
        Vec2::new(
            galley.size().x + pad_x * 2.0,
            galley.size().y + pad_y * 2.0,
        ),
        Sense::hover(),
    );
    if ui.is_rect_visible(rect) {
        ui.painter()
            .rect_filled(rect, CornerRadius::same(rounding), bg);
        ui.painter().galley(
            Pos2::new(
                rect.center().x - galley.size().x * 0.5,
                rect.center().y - galley.size().y * 0.5,
            ),
            galley,
            fg,
        );
    }
}

fn draw_status_badge_pill(ui: &mut egui::Ui, label: &str, accent: Color32) {
    draw_inline_pill_badge(
        ui,
        label,
        10.5,
        true,
        accent,
        accent.gamma_multiply(0.14),
        6,
        6.0,
        2.0,
    );
}

fn draw_centered_status_badge_rows(
    ui: &mut egui::Ui,
    pal: &ZaloPalette,
    badges: &[crate::state::UserStatusBadge],
) {
    if badges.is_empty() {
        return;
    }
    let avail_w = ui.available_width().max(40.0);
    let spacing_x = 4.0_f32;
    let row_h = (theme::scaled_size(10.5) + 8.0).ceil();
    let mut rows: Vec<(f32, Vec<(&str, Color32)>)> = Vec::new();
    let mut current_row: Vec<(&str, Color32)> = Vec::new();
    let mut current_w = 0.0_f32;

    for badge in badges {
        let accent = status_badge_tone_color(pal, badge.tone);
        let text_w = egui::WidgetText::from(theme::semibold(&badge.label, 10.5, accent))
            .into_galley(
                ui,
                Some(egui::TextWrapMode::Extend),
                f32::INFINITY,
                egui::TextStyle::Body,
            )
            .size()
            .x
            .ceil();
        let pill_w = text_w + 14.0;
        let needed = if current_row.is_empty() {
            pill_w
        } else {
            spacing_x + pill_w
        };
        if !current_row.is_empty() && current_w + needed > avail_w {
            rows.push((current_w, std::mem::take(&mut current_row)));
            current_w = pill_w;
        } else {
            current_w += needed;
        }
        current_row.push((badge.label.as_str(), accent));
    }
    if !current_row.is_empty() {
        rows.push((current_w, current_row));
    }

    for (row_w, row) in rows {
        ui.allocate_ui_with_layout(
            Vec2::new(row_w.min(avail_w), row_h),
            Layout::left_to_right(Align::Center),
            |ui| {
                ui.spacing_mut().item_spacing.x = spacing_x;
                for (label, accent) in row {
                    draw_status_badge_pill(ui, label, accent);
                }
            },
        );
    }
}

fn resolve_active_emoji_status(
    state: &AppState,
    uid: &str,
    now_ms: i64,
) -> Option<(String, Option<String>)> {
    let st = state.emoji_statuses.get(uid)?;
    if st.duration > 0 && st.created_time > 0 {
        let now_s = now_ms / 1000;
        let created_s = if st.created_time > 10_000_000_000 {
            st.created_time / 1000
        } else {
            st.created_time
        };
        if now_s > created_s + st.duration {
            return None;
        }
    }
    let cfg = state.emoji_status_configs.get(&st.emoji_id);
    let thumb_url = cfg
        .map(|c| {
            let t = c.thumb.trim();
            if !t.is_empty() { t } else { c.full.trim() }
        })
        .filter(|s| !s.is_empty())
        .map(str::to_string);
    let cap = st.caption.trim();
    if !cap.is_empty() {
        return Some((cap.to_string(), thumb_url));
    }
    if let Some(cfg) = cfg {
        let c = if !cfg.caption_vi.trim().is_empty() {
            cfg.caption_vi.trim()
        } else {
            cfg.caption_en.trim()
        };
        if !c.is_empty() {
            return Some((c.to_string(), thumb_url));
        }
    }
    thumb_url
        .is_some()
        .then(|| (tr(&state.settings.ui_language, "Trạng thái").to_string(), thumb_url))
}

fn draw_emoji_status_chip(
    ui: &mut egui::Ui,
    state: &mut AppState,
    runtime: &RuntimeHandle,
    pal: &ZaloPalette,
    caption: &str,
    thumb_url: Option<&str>,
) {
    Frame::new()
        .fill(pal.selected_bg)
        .corner_radius(CornerRadius::same(8))
        .inner_margin(Margin::symmetric(7, 2))
        .show(ui, |ui| {
            ui.horizontal(|ui| {
                ui.spacing_mut().item_spacing.x = 4.0;
                if let Some(url) = thumb_url
                    && let Some(tex_id) = avatar::ensure_image_texture(
                        state,
                        runtime,
                        &avatar::image_key_for_url("emoji_status", url),
                        url,
                    )
                {
                    let (ic_rect, _) = ui.allocate_exact_size(Vec2::splat(13.0), Sense::hover());
                    egui::Image::new((tex_id, Vec2::splat(13.0))).paint_at(ui, ic_rect);
                }
                ui.add(
                    Label::new(theme::regular(caption, 11.5, pal.accent_blue))
                        .selectable(false)
                        .truncate(),
                );
            });
        });
}

fn draw_profile_summary(
    ui: &mut egui::Ui,
    state: &mut AppState,
    runtime: &RuntimeHandle,
    pal: &ZaloPalette,
    thread: &ThreadKey,
    meta: &ThreadMeta,
) {
    let lang = state.settings.ui_language.clone();
    let now_ms = Utc::now().timestamp_millis();
    let presence = state.resolve_user_presence(&thread.thread_id, now_ms);
    let online = thread.thread_type == ThreadType::User
        && !meta.is_cloud
        && matches!(presence, UserPresenceStatus::Online { .. });

    let (subtitle, subtitle_color) = if meta.is_cloud {
        (tr(&lang, "Lưu trữ dữ liệu cá nhân").to_string(), pal.text_muted)
    } else if thread.thread_type == ThreadType::Group {
        let (count, online_count) = state
            .groups
            .get(&thread.thread_id)
            .map(|g| {
                let total = group_member_count(g);
                let mut seen = HashSet::new();
                let mut online_n = 0usize;
                for m in &g.members {
                    if !m.uid.is_empty()
                        && seen.insert(m.uid.as_str())
                        && state.is_user_online(&m.uid, now_ms)
                    {
                        online_n += 1;
                    }
                }
                for uid in &g.member_ids {
                    if !uid.is_empty()
                        && seen.insert(uid.as_str())
                        && state.is_user_online(uid, now_ms)
                    {
                        online_n += 1;
                    }
                }
                (total, online_n)
            })
            .unwrap_or((0, 0));
        let text = if online_count > 0 {
            format!(
                "{} • {count} {} • {online_count} {}",
                tr(&lang, "Nhóm"),
                tr(&lang, "thành viên"),
                tr(&lang, "đang hoạt động")
            )
        } else {
            format!("{} • {count} {}", tr(&lang, "Nhóm"), tr(&lang, "thành viên"))
        };
        (text, pal.text_muted)
    } else if let Some((label, is_on)) = format_user_presence_label(&presence, &lang) {
        (
            label,
            if is_on {
                pal.online_text
            } else {
                pal.text_muted
            },
        )
    } else {
        (tr(&lang, "Trò chuyện cá nhân").to_string(), pal.text_muted)
    };

    Frame::new()
        .inner_margin(Margin::symmetric(H_PAD as i8, 16))
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.vertical_centered(|ui| {
                let av_resp = if thread.thread_type == ThreadType::Group
                    && meta.avatar_url.trim().is_empty()
                {
                    ensure_group_collage_textures(state, runtime, &thread.thread_id);
                    let tiles = state.group_member_tiles(&thread.thread_id);
                    let total_members = state
                        .groups
                        .get(&thread.thread_id)
                        .map(|g| g.total_member.max(0) as usize)
                        .unwrap_or(tiles.len());
                    avatar::draw_group_collage_avatar_with_count(
                        ui,
                        60.0,
                        &tiles,
                        total_members.max(tiles.len()),
                        &meta.title,
                    )
                } else {
                    avatar::draw_avatar_on(
                        ui,
                        state,
                        runtime,
                        pal,
                        &meta.avatar_url,
                        &meta.title,
                        60.0,
                        online,
                        meta.is_cloud,
                        pal.sidebar_bg,
                    )
                };
                if thread.thread_type == ThreadType::User && !meta.is_cloud {
                    if av_resp
                        .on_hover_cursor(CursorIcon::PointingHand)
                        .on_hover_text(tr(&lang, "Xem hồ sơ"))
                        .clicked()
                    {
                        state.modal = ModalKind::UserProfile(thread.thread_id.clone());
                    }
                } else if thread.thread_type == ThreadType::Group
                    && av_resp
                        .on_hover_cursor(CursorIcon::PointingHand)
                        .on_hover_text(tr(&lang, "Quản lý nhóm"))
                        .clicked()
                {
                    open_group_management(state, runtime, &thread.thread_id, GroupMgmtTab::Settings);
                }

                ui.add_space(10.0);

                let (_, can_rename_group, can_add_members) = if thread.thread_type == ThreadType::Group
                {
                    group_permissions(state, &thread.thread_id)
                } else {
                    (false, false, false)
                };
                let title_clickable = !meta.is_cloud
                    && (thread.thread_type == ThreadType::User || can_rename_group);
                let title_resp = ui.add(
                    Label::new(theme::semibold(&meta.title, 16.0, pal.text_primary))
                        .sense(if title_clickable {
                            Sense::click()
                        } else {
                            Sense::hover()
                        })
                        .selectable(false)
                        .wrap(),
                );
                let title_resp = if title_clickable {
                    let resp = title_resp.on_hover_cursor(CursorIcon::PointingHand);
                    if thread.thread_type == ThreadType::Group {
                        resp.on_hover_text(tr(&lang, "Đổi tên nhóm"))
                    } else {
                        resp.on_hover_text(tr(&lang, "Xem hồ sơ"))
                    }
                } else {
                    title_resp
                };
                if thread.thread_type == ThreadType::User && !meta.is_cloud && title_resp.clicked()
                {
                    state.modal = ModalKind::UserProfile(thread.thread_id.clone());
                } else if thread.thread_type == ThreadType::Group
                    && can_rename_group
                    && title_resp.clicked()
                {
                    state.modal = ModalKind::RenameGroup {
                        group_id: thread.thread_id.clone(),
                        name: meta.title.clone(),
                    };
                }

                ui.add_space(2.0);
                ui.label(RichText::new(&subtitle).size(theme::scaled_size(12.5)).color(subtitle_color));
                if thread.thread_type == ThreadType::User && !meta.is_cloud {
                    let badges = state.collect_user_status_badges(&thread.thread_id, false, true, &lang);
                    let emoji_status = resolve_active_emoji_status(state, &thread.thread_id, now_ms);
                    if !badges.is_empty() {
                        ui.add_space(6.0);
                        draw_centered_status_badge_rows(ui, pal, &badges);
                    }
                    if let Some((es_cap, es_thumb)) = &emoji_status {
                        ui.add_space(5.0);
                        let es_text_w = egui::WidgetText::from(theme::regular(
                            es_cap,
                            11.5,
                            pal.accent_blue,
                        ))
                        .into_galley(
                            ui,
                            Some(egui::TextWrapMode::Extend),
                            f32::INFINITY,
                            egui::TextStyle::Body,
                        )
                        .size()
                        .x
                        .ceil();
                        let chip_w = (es_text_w
                            + if es_thumb.is_some() { 17.0 } else { 0.0 }
                            + 16.0)
                            .min(ui.available_width().max(40.0));
                        let chip_h = (theme::scaled_size(11.5) + 10.0).ceil();
                        ui.allocate_ui_with_layout(
                            Vec2::new(chip_w, chip_h),
                            Layout::left_to_right(Align::Center),
                            |ui| {
                                draw_emoji_status_chip(
                                    ui,
                                    state,
                                    runtime,
                                    pal,
                                    es_cap,
                                    es_thumb.as_deref(),
                                );
                            },
                        );
                    }
                    if !state.user_is_oa(&thread.thread_id).0
                        && let Some(bio) = state
                            .users
                            .get(&thread.thread_id)
                            .map(|u| u.status.trim())
                            .filter(|s| !s.is_empty())
                    {
                        ui.add_space(5.0);
                        ui.add(
                            Label::new(
                                RichText::new(bio)
                                    .size(theme::scaled_size(12.0))
                                    .color(pal.text_secondary),
                            )
                            .selectable(false)
                            .wrap(),
                        );
                    }
                } else if thread.thread_type == ThreadType::Group
                    && let Some(desc) = state
                        .groups
                        .get(&thread.thread_id)
                        .map(|g| g.description.trim())
                        .filter(|d| !d.is_empty())
                {
                    ui.add_space(6.0);
                    ui.add(
                        Label::new(
                            RichText::new(desc)
                                .size(theme::scaled_size(12.0))
                                .color(pal.text_secondary),
                        )
                        .selectable(false)
                        .wrap(),
                    );
                }
                ui.add_space(16.0);

                if thread.thread_type == ThreadType::Group {
                    ui.columns(4, |cols| {
                        draw_mute_quick_action(&mut cols[0], runtime, &lang, pal, thread, meta.is_muted);
                        draw_pin_quick_action(&mut cols[1], runtime, &lang, pal, thread, meta.is_pinned);
                        if draw_quick_action(
                            &mut cols[2],
                            pal,
                            IconKind::Search,
                            tr(&lang, "Tìm kiếm"),
                            state.in_chat_search_open,
                        )
                        .clicked()
                        {
                            toggle_in_chat_search(state);
                        }
                        let add_resp = cols[3].add_enabled_ui(can_add_members, |ui| {
                            draw_quick_action(ui, pal, IconKind::UserPlus, tr(&lang, "Thêm"), false)
                        });
                        if add_resp
                            .inner
                            .on_disabled_hover_text(tr(
                                &lang,
                                "Chỉ Trưởng/Phó nhóm mới có thể thêm thành viên",
                            ))
                            .clicked()
                            && can_add_members
                        {
                            state.modal = ModalKind::AddGroupMembers {
                                group_id: thread.thread_id.clone(),
                                search: String::new(),
                                selected_uids: HashSet::new(),
                            };
                        }
                    });
                    ui.add_space(10.0);

                    let pending_count = state
                        .groups
                        .get(&thread.thread_id)
                        .map(|g| parse_pending_approve_uids(&g.pending_approve_json).len())
                        .unwrap_or(0);
                    let mgmt_base = tr(&lang, "Quản lý nhóm");
                    let mgmt_label = if pending_count > 0 {
                        format!("{mgmt_base} ({pending_count} {})", tr(&lang, "chờ duyệt"))
                    } else {
                        mgmt_base.to_string()
                    };
                    let mgmt_resp = ui
                        .add_sized(
                            Vec2::new(ui.available_width(), 34.0),
                            Button::new(theme::semibold(&mgmt_label, 13.0, pal.accent_blue))
                                .fill(pal.selected_bg)
                                .stroke(Stroke::new(1.0, pal.border))
                                .corner_radius(CornerRadius::same(8)),
                        )
                        .on_hover_cursor(CursorIcon::PointingHand);
                    mgmt_resp.widget_info(|| {
                        egui::WidgetInfo::labeled(egui::Role::Button, true, &mgmt_label)
                    });
                    if mgmt_resp.clicked() {
                        open_group_management(
                            state,
                            runtime,
                            &thread.thread_id,
                            if pending_count > 0 {
                                GroupMgmtTab::Pending
                            } else {
                                GroupMgmtTab::Settings
                            },
                        );
                    }
                } else if !meta.is_cloud {
                    ui.columns(4, |cols| {
                        draw_mute_quick_action(&mut cols[0], runtime, &lang, pal, thread, meta.is_muted);
                        draw_pin_quick_action(&mut cols[1], runtime, &lang, pal, thread, meta.is_pinned);
                        if draw_quick_action(
                            &mut cols[2],
                            pal,
                            IconKind::Search,
                            tr(&lang, "Tìm kiếm"),
                            state.in_chat_search_open,
                        )
                        .clicked()
                        {
                            toggle_in_chat_search(state);
                        }
                        if draw_quick_action(
                            &mut cols[3],
                            pal,
                            IconKind::GroupPlus,
                            tr(&lang, "Tạo nhóm"),
                            false,
                        )
                        .clicked()
                        {
                            let mut selected_uids = HashSet::new();
                            if state
                                .users
                                .get(&thread.thread_id)
                                .is_some_and(|u| u.is_friend)
                            {
                                selected_uids.insert(thread.thread_id.clone());
                            }
                            state.modal = ModalKind::CreateGroup {
                                name: String::new(),
                                search: String::new(),
                                selected_uids,
                                avatar_path: None,
                                error: None,
                            };
                        }
                    });
                } else {
                    ui.columns(3, |cols| {
                        draw_mute_quick_action(&mut cols[0], runtime, &lang, pal, thread, meta.is_muted);
                        draw_pin_quick_action(&mut cols[1], runtime, &lang, pal, thread, meta.is_pinned);
                        if draw_quick_action(
                            &mut cols[2],
                            pal,
                            IconKind::Search,
                            tr(&lang, "Tìm kiếm"),
                            state.in_chat_search_open,
                        )
                        .clicked()
                        {
                            toggle_in_chat_search(state);
                        }
                    });
                }
            });
        });
}

fn draw_peer_details_section(
    ui: &mut egui::Ui,
    state: &mut AppState,
    runtime: &RuntimeHandle,
    pal: &ZaloPalette,
    thread: &ThreadKey,
) {
    let lang = state.settings.ui_language.clone();
    let uid = &thread.thread_id;
    let user_opt = state.users.get(uid).cloned();
    let (is_oa, _) = state.user_is_oa(uid);
    let alias_text = user_opt
        .as_ref()
        .map(|u| u.alias.trim().to_string())
        .unwrap_or_default();
    let real_name = state.resolve_sender_real_name(uid, uid);

    Frame::new()
        .inner_margin(Margin::symmetric(H_PAD as i8, 10))
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            let mut has_above = false;
            if !is_oa {
                has_above = true;
                ui.horizontal(|ui| {
                    ui.allocate_ui_with_layout(
                        Vec2::new((ui.available_width() - 36.0).max(80.0), 0.0),
                        Layout::top_down(Align::LEFT),
                        |ui| {
                            ui.label(
                                RichText::new(tr(&lang, "Tên gợi nhớ"))
                                    .size(theme::scaled_size(12.0))
                                    .color(pal.text_muted),
                            );
                            let shown = if alias_text.is_empty() {
                                tr(&lang, "Chưa đặt tên gợi nhớ")
                            } else {
                                alias_text.as_str()
                            };
                            ui.add(
                                Label::new(theme::semibold(
                                    shown,
                                    13.5,
                                    if alias_text.is_empty() {
                                        pal.text_secondary
                                    } else {
                                        pal.text_primary
                                    },
                                ))
                                .wrap(),
                            );
                        },
                    );
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        let alias_tip = tr(&lang, "Đổi tên gợi nhớ");
                        let alias_resp = icons::icon_button(
                            ui,
                            Vec2::splat(28.0),
                            15.0,
                            IconKind::Edit,
                            pal.text_secondary,
                            pal.input_bg,
                            pal.hover_bg,
                            pal.selected_bg,
                            false,
                            6.0,
                            alias_tip,
                        );
                        alias_resp.widget_info(|| {
                            egui::WidgetInfo::labeled(egui::Role::Button, true, alias_tip)
                        });
                        if alias_resp.clicked() {
                            state.modal = ModalKind::AliasEdit {
                                uid: uid.clone(),
                                current_name: real_name.clone(),
                                alias_input: alias_text.clone(),
                                return_to_profile: false,
                            };
                        }
                    });
                });
            }

            if !is_oa && thread.thread_type == ThreadType::User && uid != &state.self_uid {
                if has_above {
                    ui.add_space(10.0);
                }
                has_above = true;
                let target_name = state.user_display_label(uid, &real_name);
                let multi_label = tr(&lang, "Mời / Xóa nhiều nhóm");
                let multi_resp = ui
                    .add_sized(
                        Vec2::new(ui.available_width(), 32.0),
                        Button::new(theme::semibold(multi_label, 12.5, pal.accent_blue))
                            .fill(pal.selected_bg)
                            .stroke(Stroke::new(1.0, pal.border))
                            .corner_radius(CornerRadius::same(8)),
                    )
                    .on_hover_cursor(CursorIcon::PointingHand);
                multi_resp.widget_info(|| {
                    egui::WidgetInfo::labeled(egui::Role::Button, true, multi_label)
                });
                if multi_resp.clicked() {
                    state.modal = ModalKind::MultiGroupMemberAction {
                        target_uid: uid.clone(),
                        target_name,
                        is_kick: false,
                        selected_gids: HashSet::new(),
                        search: String::new(),
                    };
                }
            }

            if let Some(oa) = extract_oa_profile_info(state, uid) {
                let oa_blocked = user_opt.as_ref().is_some_and(|u| u.is_blocked);
                if has_above {
                    ui.add_space(10.0);
                }
                Frame::new()
                    .fill(pal.card_bg)
                    .corner_radius(CornerRadius::same(10))
                    .inner_margin(Margin::same(10))
                    .stroke(Stroke::new(1.0, pal.border))
                    .show(ui, |ui| {
                        ui.set_width(ui.available_width());
                        ui.horizontal_wrapped(|ui| {
                            ui.spacing_mut().item_spacing.x = 6.0;
                            ui.label(theme::semibold(
                                tr(&lang, "Tài khoản chính thức"),
                                13.0,
                                pal.text_primary,
                            ));
                            if oa.verified {
                                Frame::new()
                                    .fill(pal.selected_bg)
                                    .corner_radius(CornerRadius::same(6))
                                    .inner_margin(Margin::symmetric(6, 2))
                                    .show(ui, |ui| {
                                        ui.horizontal(|ui| {
                                            ui.spacing_mut().item_spacing.x = 3.0;
                                            let (ic_r, _) = ui.allocate_exact_size(
                                                Vec2::splat(12.0),
                                                Sense::hover(),
                                            );
                                            icons::paint_icon(
                                                ui.painter(),
                                                ic_r.center(),
                                                11.0,
                                                IconKind::Check,
                                                pal.accent_blue,
                                            );
                                            ui.label(theme::semibold(
                                                tr(&lang, "Đã xác thực"),
                                                11.0,
                                                pal.accent_blue,
                                            ));
                                        });
                                    });
                            }
                        });
                        if let Some(cat) = oa.category.as_deref() {
                            ui.add_space(4.0);
                            ui.label(
                                RichText::new(cat)
                                    .size(theme::scaled_size(11.5))
                                    .color(pal.accent_blue),
                            );
                        }
                        if let Some(desc) = oa.description.as_deref() {
                            ui.add_space(4.0);
                            ui.add(
                                Label::new(
                                    RichText::new(desc)
                                        .size(theme::scaled_size(12.0))
                                        .color(pal.text_secondary),
                                )
                                .wrap(),
                            );
                        }
                        let has_extra_rows = oa.address.is_some()
                            || oa.open_time.is_some()
                            || oa.hotline.is_some()
                            || oa.website.is_some();
                        if has_extra_rows {
                            ui.add_space(6.0);
                            if let Some(addr) = oa.address.as_deref() {
                                draw_oa_info_row(
                                    ui,
                                    state,
                                    pal,
                                    &lang,
                                    tr(&lang, "Địa chỉ"),
                                    addr,
                                    false,
                                );
                            }
                            if let Some(open_time) = oa.open_time.as_deref() {
                                draw_oa_info_row(
                                    ui,
                                    state,
                                    pal,
                                    &lang,
                                    tr(&lang, "Giờ mở cửa"),
                                    open_time,
                                    false,
                                );
                            }
                            if let Some(hotline) = oa.hotline.as_deref() {
                                draw_oa_info_row(
                                    ui,
                                    state,
                                    pal,
                                    &lang,
                                    tr(&lang, "Hotline"),
                                    hotline,
                                    true,
                                );
                            }
                            if let Some(website) = oa.website.as_deref() {
                                draw_oa_info_row(
                                    ui,
                                    state,
                                    pal,
                                    &lang,
                                    tr(&lang, "Website"),
                                    website,
                                    true,
                                );
                            }
                        }
                        ui.add_space(8.0);
                        let oa_btn_lbl = if oa_blocked {
                            tr(&lang, "Bỏ chặn Official Account")
                        } else {
                            tr(&lang, "Chặn Official Account")
                        };
                        let oa_btn_col = if oa_blocked {
                            pal.accent_blue
                        } else {
                            pal.danger_red
                        };
                        let oa_resp = ui
                            .add_sized(
                                Vec2::new(ui.available_width(), 32.0),
                                Button::new(
                                    RichText::new(oa_btn_lbl)
                                        .size(theme::scaled_size(12.5))
                                        .color(oa_btn_col),
                                )
                                .fill(pal.input_bg)
                                .stroke(Stroke::new(1.0, pal.border))
                                .corner_radius(CornerRadius::same(8)),
                            )
                            .on_hover_cursor(CursorIcon::PointingHand);
                        oa_resp.widget_info(|| {
                            egui::WidgetInfo::labeled(egui::Role::Button, true, oa_btn_lbl)
                        });
                        if oa_resp.clicked() {
                            if let Some(u) = state.users.get_mut(uid) {
                                u.is_blocked = !oa_blocked;
                            }
                            runtime.send(UiCommand::SetOaBlocked {
                                oa_id: uid.clone(),
                                blocked: !oa_blocked,
                            });
                        }
                    });
            }
        });

    let common_expanded_id = ui.make_persistent_id(("drawer_common_groups_open", uid));
    let mut common_expanded = ui
        .ctx()
        .data(|d| d.get_temp::<bool>(common_expanded_id).unwrap_or(false));
    let common_ids = state.common_groups_by_uid.get(uid).cloned().unwrap_or_default();

    if draw_collapsible_header(
        ui,
        pal,
        &format!("{} ({})", tr(&lang, "Nhóm chung"), common_ids.len()),
        common_expanded,
    )
    .clicked()
    {
        common_expanded = !common_expanded;
        ui.ctx()
            .data_mut(|d| d.insert_temp(common_expanded_id, common_expanded));
        if common_expanded {
            runtime.send(UiCommand::LoadCommonGroups(uid.clone()));
        }
    }

    if common_expanded {
        Frame::new()
            .inner_margin(Margin::symmetric(H_PAD as i8, 6))
            .show(ui, |ui| {
                ui.set_width(ui.available_width());
                if common_ids.is_empty() {
                    ui.label(
                        RichText::new(tr(&lang, "Chưa có nhóm chung"))
                            .size(theme::scaled_size(12.5))
                            .color(pal.text_muted),
                    );
                } else {
                    for gid in &common_ids {
                        ui.push_id(("common_grp", gid), |ui| {
                            let grp = state.groups.get(gid).cloned();
                            let (gname, gavt, gcount) = grp
                                .as_ref()
                                .map(|g| {
                                    let n = if g.name.is_empty() {
                                        format!("{} {}", tr(&lang, "Nhóm"), g.group_id)
                                    } else {
                                        g.name.clone()
                                    };
                                    (n, g.avatar.clone(), group_member_count(g))
                                })
                                .unwrap_or_else(|| {
                                    (format!("{} {gid}", tr(&lang, "Nhóm")), String::new(), 0)
                                });
                            let sub = if gcount > 0 {
                                format!("{gcount} {}", tr(&lang, "thành viên"))
                            } else {
                                tr(&lang, "Nhóm").to_string()
                            };
                            let collage_gid = gavt.trim().is_empty().then_some(gid.as_str());
                            if draw_compact_group_row(
                                ui,
                                state,
                                runtime,
                                &gavt,
                                &gname,
                                &sub,
                                collage_gid,
                            )
                            .clicked()
                            {
                                let next = ThreadKey::group(gid);
                                if !is_locked_hidden_thread(state, &next) {
                                    state.selected_thread = Some(next.clone());
                                    state.nav_tab = NavTab::Messages;
                                    state.in_chat_search_open = false;
                                    state.in_chat_search_query.clear();
                                    state.in_chat_search_results.clear();
                                    runtime.send(UiCommand::SelectConversation(next));
                                }
                            }
                            ui.add_space(4.0);
                        });
                    }
                }
            });
    }

    let tmap_key = AppState::thread_map_key(&thread.thread_id, thread.thread_type);
    let reminders = state
        .reminders_by_thread
        .get(&tmap_key)
        .cloned()
        .unwrap_or_default();
    let rem_expanded_id = ui.make_persistent_id(("drawer_peer_reminders_open", &tmap_key));
    let mut rem_expanded = ui
        .ctx()
        .data(|d| d.get_temp::<bool>(rem_expanded_id).unwrap_or(false));

    if draw_collapsible_header(
        ui,
        pal,
        &format!("{} ({})", tr(&lang, "Nhắc hẹn"), reminders.len()),
        rem_expanded,
    )
    .clicked()
    {
        rem_expanded = !rem_expanded;
        ui.ctx()
            .data_mut(|d| d.insert_temp(rem_expanded_id, rem_expanded));
        if rem_expanded {
            runtime.send(UiCommand::LoadThreadBoard(thread.clone()));
        }
    }

    if rem_expanded {
        Frame::new()
            .inner_margin(Margin::symmetric(H_PAD as i8, 8))
            .show(ui, |ui| {
                ui.set_width(ui.available_width());
                if ui
                    .button(
                        RichText::new(tr(&lang, "+ Tạo nhắc hẹn"))
                            .size(theme::scaled_size(12.5))
                            .color(pal.accent_blue),
                    )
                    .on_hover_cursor(CursorIcon::PointingHand)
                    .clicked()
                {
                    let (date_str, time_str) = default_reminder_date_time(1);
                    state.modal = ModalKind::CreateBoardItem {
                        thread: thread.clone(),
                        is_reminder: true,
                        title: String::new(),
                        hours_from_now: 1,
                        repeat: 0,
                        pin: false,
                        edit_topic_id: None,
                        date_str,
                        time_str,
                    };
                }
                ui.add_space(6.0);
                if reminders.is_empty() {
                    ui.label(
                        RichText::new(tr(&lang, "Chưa có nhắc hẹn nào"))
                            .size(theme::scaled_size(12.5))
                            .color(pal.text_muted),
                    );
                } else {
                    let show_all_id = egui::Id::unique(("drawer_peer_rem_all", &tmap_key));
                    let limit = board_list_limit(ui, show_all_id, reminders.len(), 20);
                    for rem in reminders.iter().take(limit) {
                        ui.push_id(("peer_rem", &rem.id), |ui| {
                            draw_reminder_card(ui, state, runtime, pal, thread, rem, false);
                            ui.add_space(6.0);
                        });
                    }
                    draw_board_limit_toggle(ui, pal, &lang, show_all_id, reminders.len(), 20);
                }
            });
    }
}

#[derive(Default)]
struct OaProfileInfo {
    verified: bool,
    category: Option<String>,
    description: Option<String>,
    address: Option<String>,
    hotline: Option<String>,
    open_time: Option<String>,
    website: Option<String>,
}

fn draw_oa_info_row(
    ui: &mut egui::Ui,
    state: &mut AppState,
    pal: &ZaloPalette,
    lang: &str,
    label: &str,
    value: &str,
    copyable: bool,
) {
    let scale = theme::current_font_scale().max(1.0);
    ui.horizontal(|ui| {
        ui.spacing_mut().item_spacing.x = 6.0;
        ui.allocate_ui_with_layout(
            Vec2::new((78.0 * scale).round(), (18.0 * scale).round()),
            Layout::left_to_right(Align::Min),
            |ui| {
                ui.label(
                    RichText::new(label)
                        .size(theme::scaled_size(11.5))
                        .color(pal.text_muted),
                );
            },
        );
        ui.with_layout(Layout::right_to_left(Align::Min), |ui| {
            if copyable {
                let copy_tip = tr(lang, "Sao chép");
                let copy_resp = icons::icon_button(
                    ui,
                    Vec2::splat(20.0),
                    12.0,
                    IconKind::Copy,
                    pal.text_secondary,
                    Color32::TRANSPARENT,
                    pal.hover_bg,
                    pal.selected_bg,
                    false,
                    5.0,
                    copy_tip,
                );
                copy_resp.widget_info(|| {
                    egui::WidgetInfo::labeled(egui::Role::Button, true, format!("{copy_tip} {label}"))
                });
                if copy_resp.clicked() {
                    copy_text_to_clipboard(
                        state,
                        value,
                        tr(lang, "Đã sao chép"),
                        tr(lang, "Không sao chép được nội dung"),
                    );
                }
            }
            let val_w = ui.available_width().max(40.0);
            ui.allocate_ui_with_layout(
                Vec2::new(val_w, 0.0),
                Layout::top_down(Align::LEFT),
                |ui| {
                    ui.set_width(val_w);
                    ui.add(
                        Label::new(
                            RichText::new(value)
                                .size(theme::scaled_size(12.0))
                                .color(pal.text_primary),
                        )
                        .wrap(),
                    );
                },
            );
        });
    });
}

fn pick_oa_str(val: &serde_json::Value, keys: &[&str]) -> Option<String> {
    keys.iter()
        .find_map(|k| val.get(*k))
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
}

fn merge_oa_json_fields(oa_val: &serde_json::Value, out: &mut OaProfileInfo) {
    if oa_val.get("isVerified").and_then(|v| v.as_bool()).unwrap_or(false)
        || oa_val.get("verified").and_then(|v| v.as_bool()).unwrap_or(false)
        || oa_val
            .get("accountType")
            .or_else(|| oa_val.get("account_type"))
            .and_then(|v| v.as_i64())
            .is_some_and(|t| zalo_proto::is_oa_verified_type(t as i32))
    {
        out.verified = true;
    }
    if out.category.is_none() {
        out.category = pick_oa_str(oa_val, &["cateName", "category"]);
    }
    if out.description.is_none() {
        out.description = pick_oa_str(oa_val, &["description", "desc"]);
    }
    if out.address.is_none() {
        out.address = pick_oa_str(oa_val, &["address"]);
    }
    if out.hotline.is_none() {
        out.hotline = pick_oa_str(oa_val, &["hotline"]);
    }
    if out.open_time.is_none() {
        out.open_time = pick_oa_str(oa_val, &["openTime", "open_time"]);
    }
    if out.website.is_none() {
        out.website = pick_oa_str(oa_val, &["website"]);
    }
}

fn extract_oa_profile_info(state: &AppState, uid: &str) -> Option<OaProfileInfo> {
    let tmap_key = AppState::thread_map_key(uid, ThreadType::User);
    let mut has_signal = state
        .conversations
        .iter()
        .any(|c| c.thread_id == uid && c.title.contains("Official Account"));
    let mut out = OaProfileInfo::default();

    if let Some(u) = state.users.get(uid) {
        if zalo_proto::is_oa_account_type(u.account_type) {
            has_signal = true;
        }
        if zalo_proto::is_oa_verified_type(u.account_type) {
            out.verified = true;
        }
        if !u.oa_info_json.trim().is_empty()
            && let Ok(oa_val) = serde_json::from_str::<serde_json::Value>(&u.oa_info_json)
            && !oa_val.is_null()
            && oa_val.as_object().is_none_or(|o| !o.is_empty())
        {
            has_signal = true;
            merge_oa_json_fields(&oa_val, &mut out);
        }
    }

    if let Some(msgs) = state.messages_by_thread.get(&tmap_key) {
        for m in msgs.iter().rev() {
            if m.msg_type.starts_with("oa")
                || m.content_json.contains("\"oaId\"")
                || m.content_json.contains("\"oaid\"")
                || m.extra_json.contains("\"oaInfo\"")
            {
                has_signal = true;
            }
            if !m.extra_json.trim().is_empty()
                && let Ok(val) = serde_json::from_str::<serde_json::Value>(&m.extra_json)
            {
                let oa = val
                    .get("oaInfo")
                    .or_else(|| val.get("propertyExt").and_then(|p| p.get("oaInfo")));
                if let Some(oa_val) = oa {
                    has_signal = true;
                    merge_oa_json_fields(oa_val, &mut out);
                }
                if let Some(at) = val
                    .get("accountType")
                    .or_else(|| val.get("account_type"))
                    .or_else(|| val.get("propertyExt").and_then(|p| p.get("accountType")))
                    .and_then(|v| v.as_i64())
                {
                    if zalo_proto::is_oa_account_type(at as i32) {
                        has_signal = true;
                    }
                    if zalo_proto::is_oa_verified_type(at as i32) {
                        out.verified = true;
                    }
                }
            }
        }
    }

    if !has_signal {
        return None;
    }

    if out.description.is_none() {
        out.description = state
            .users
            .get(uid)
            .map(|u| u.status.trim())
            .filter(|s| !s.is_empty())
            .map(str::to_string);
    }

    Some(out)
}

fn draw_group_board_section(
    ui: &mut egui::Ui,
    state: &mut AppState,
    runtime: &RuntimeHandle,
    pal: &ZaloPalette,
    thread: &ThreadKey,
) {
    let tmap_key = AppState::thread_map_key(&thread.thread_id, thread.thread_type);
    let expanded_id = egui::Id::unique(("drawer_group_board_open", &tmap_key));
    let mut expanded = ui
        .ctx()
        .data(|d| d.get_temp::<bool>(expanded_id).unwrap_or(false));

    if state.drawer_open_board_requested {
        state.drawer_open_board_requested = false;
        expanded = true;
        ui.ctx().data_mut(|d| d.insert_temp(expanded_id, true));
        let loaded_flag_id = egui::Id::unique(("drawer_board_loaded", &tmap_key));
        if !ui.ctx().data(|d| d.get_temp::<bool>(loaded_flag_id).unwrap_or(false)) {
            ui.ctx().data_mut(|d| d.insert_temp(loaded_flag_id, true));
            runtime.send(UiCommand::LoadThreadBoard(thread.clone()));
        }
    }

    let board_topics = state
        .board_items_by_thread
        .get(&tmap_key)
        .cloned()
        .unwrap_or_default();
    let reminders = state
        .reminders_by_thread
        .get(&tmap_key)
        .cloned()
        .unwrap_or_default();
    let pinned_topics = state
        .pinned_topics_by_thread
        .get(&tmap_key)
        .cloned()
        .unwrap_or_default();

    let lang = state.settings.ui_language.clone();
    let board_total = board_topics.len() + reminders.len();
    let board_title = tr(&lang, "Bảng tin nhóm");
    let header_title = if board_total == 0 && pinned_topics.is_empty() {
        board_title.to_string()
    } else if board_total == 0 {
        format!("{board_title} ({})", pinned_topics.len())
    } else {
        format!("{board_title} ({board_total})")
    };

    if draw_collapsible_header(ui, pal, &header_title, expanded).clicked() {
        expanded = !expanded;
        ui.ctx().data_mut(|d| d.insert_temp(expanded_id, expanded));
        if expanded {
            let loaded_flag_id = egui::Id::unique(("drawer_board_loaded", &tmap_key));
            let already = ui.ctx().data(|d| d.get_temp::<bool>(loaded_flag_id).unwrap_or(false));
            if !already {
                ui.ctx().data_mut(|d| d.insert_temp(loaded_flag_id, true));
                runtime.send(UiCommand::LoadThreadBoard(thread.clone()));
            }
        }
    }

    if !expanded {
        return;
    }

    let subtab_id = ui.make_persistent_id(("drawer_board_subtab", &tmap_key));
    let mut subtab = ui
        .ctx()
        .data(|d| d.get_temp::<BoardSubTab>(subtab_id).unwrap_or_default());

    Frame::new()
        .inner_margin(Margin::symmetric(H_PAD as i8, 8))
        .show(ui, |ui| {
            ui.set_width(ui.available_width());

            ui.horizontal(|ui| {
                ui.allocate_ui_with_layout(
                    Vec2::new((ui.available_width() - 32.0).max(160.0), 0.0),
                    Layout::left_to_right(Align::Center).with_main_wrap(true),
                    |ui| {
                        ui.spacing_mut().item_spacing = egui::vec2(6.0, 6.0);
                        for (cand, raw_label) in [
                            (BoardSubTab::Notes, "Ghi chú"),
                            (BoardSubTab::Reminders, "Nhắc hẹn"),
                            (BoardSubTab::Polls, "Bình chọn"),
                            (BoardSubTab::Pinned, "Đã ghim"),
                        ] {
                            let label = tr(&lang, raw_label);
                            let active = subtab == cand;
                            let tab_resp = ui
                                .add(
                                    Button::new(RichText::new(label).size(theme::scaled_size(12.0)).color(if active {
                                        pal.accent_blue
                                    } else {
                                        pal.text_secondary
                                    }))
                                    .fill(if active { pal.selected_bg } else { pal.input_bg })
                                    .stroke(Stroke::new(
                                        1.0,
                                        if active { pal.accent_blue } else { pal.border },
                                    ))
                                    .corner_radius(CornerRadius::same(14))
                                    .min_size(Vec2::new(62.0, 26.0)),
                                )
                                .on_hover_cursor(CursorIcon::PointingHand);
                            tab_resp.widget_info(|| {
                                egui::WidgetInfo::labeled(egui::Role::Button, true, label)
                            });
                            if tab_resp.clicked() {
                                subtab = cand;
                                ui.ctx().data_mut(|d| d.insert_temp(subtab_id, subtab));
                            }
                        }
                    },
                );
                ui.with_layout(Layout::right_to_left(Align::TOP), |ui| {
                    let refresh_tip = tr(&lang, "Làm mới bảng tin");
                    let refresh_resp = icons::icon_button(
                        ui,
                        Vec2::splat(26.0),
                        14.0,
                        IconKind::Rotate,
                        pal.text_secondary,
                        pal.input_bg,
                        pal.hover_bg,
                        pal.selected_bg,
                        false,
                        13.0,
                        refresh_tip,
                    );
                    refresh_resp.widget_info(|| {
                        egui::WidgetInfo::labeled(egui::Role::Button, true, refresh_tip)
                    });
                    if refresh_resp.clicked() {
                        runtime.send(UiCommand::LoadThreadBoard(thread.clone()));
                    }
                });
            });

            let (can_create_post, _) = group_board_permissions(state, &thread.thread_id);
            ui.add_space(8.0);
            ui.horizontal(|ui| {
                ui.spacing_mut().item_spacing.x = 6.0;
                let note_btn_lbl = tr(&lang, "+ Tạo ghi chú");
                let note_btn_resp = ui
                    .add_enabled(
                        can_create_post,
                        Button::new(
                            RichText::new(note_btn_lbl)
                                .size(theme::scaled_size(12.0))
                                .color(if can_create_post { pal.accent_blue } else { pal.text_muted }),
                        ),
                    )
                    .on_hover_cursor(if can_create_post { CursorIcon::PointingHand } else { CursorIcon::NotAllowed })
                    .on_disabled_hover_text(tr(&lang, "Chỉ trưởng/phó nhóm mới có thể tạo ghi chú"));
                note_btn_resp.widget_info(|| {
                    egui::WidgetInfo::labeled(egui::Role::Button, can_create_post, note_btn_lbl)
                });
                if note_btn_resp.clicked()
                {
                    let (date_str, time_str) = default_reminder_date_time(1);
                    state.modal = ModalKind::CreateBoardItem {
                        thread: thread.clone(),
                        is_reminder: false,
                        title: String::new(),
                        hours_from_now: 1,
                        repeat: 0,
                        pin: true,
                        edit_topic_id: None,
                        date_str,
                        time_str,
                    };
                }
                let rem_btn_lbl = tr(&lang, "+ Tạo nhắc hẹn");
                let rem_btn_resp = ui
                    .add_enabled(
                        can_create_post,
                        Button::new(
                            RichText::new(rem_btn_lbl)
                                .size(theme::scaled_size(12.0))
                                .color(if can_create_post { pal.accent_blue } else { pal.text_muted }),
                        ),
                    )
                    .on_hover_cursor(if can_create_post { CursorIcon::PointingHand } else { CursorIcon::NotAllowed })
                    .on_disabled_hover_text(tr(&lang, "Chỉ trưởng/phó nhóm mới có thể tạo nhắc hẹn"));
                rem_btn_resp.widget_info(|| {
                    egui::WidgetInfo::labeled(egui::Role::Button, can_create_post, rem_btn_lbl)
                });
                if rem_btn_resp.clicked()
                {
                    let (date_str, time_str) = default_reminder_date_time(1);
                    state.modal = ModalKind::CreateBoardItem {
                        thread: thread.clone(),
                        is_reminder: true,
                        title: String::new(),
                        hours_from_now: 1,
                        repeat: 0,
                        pin: false,
                        edit_topic_id: None,
                        date_str,
                        time_str,
                    };
                }
            });

            ui.add_space(8.0);
            match subtab {
                BoardSubTab::Notes => {
                    draw_board_notes_tab(
                        ui,
                        state,
                        runtime,
                        pal,
                        thread,
                        &board_topics,
                        &pinned_topics,
                    );
                }
                BoardSubTab::Reminders => {
                    if reminders.is_empty() {
                        draw_empty_media_label(ui, pal, tr(&lang, "Chưa có nhắc hẹn nào"));
                    } else {
                        let show_all_id = egui::Id::unique(("drawer_grp_rem_all", &tmap_key));
                        let limit = board_list_limit(ui, show_all_id, reminders.len(), 20);
                        for rem in reminders.iter().take(limit) {
                            ui.push_id(("grp_rem", &rem.id), |ui| {
                                draw_reminder_card(ui, state, runtime, pal, thread, rem, true);
                                ui.add_space(6.0);
                            });
                        }
                        draw_board_limit_toggle(ui, pal, &lang, show_all_id, reminders.len(), 20);
                    }
                }
                BoardSubTab::Polls => {
                    draw_board_polls_tab(
                        ui,
                        state,
                        runtime,
                        pal,
                        thread,
                        &board_topics,
                        &pinned_topics,
                    );
                }
                BoardSubTab::Pinned => {
                    draw_board_pinned_tab(ui, state, runtime, pal, thread, &pinned_topics);
                }
            }
        });
}

fn board_list_limit(ui: &egui::Ui, show_all_id: egui::Id, total: usize, page_size: usize) -> usize {
    if total <= page_size {
        return total;
    }
    let show_all = ui.ctx().data(|d| d.get_temp::<bool>(show_all_id).unwrap_or(false));
    if show_all { total } else { page_size }
}

fn draw_board_limit_toggle(
    ui: &mut egui::Ui,
    pal: &ZaloPalette,
    lang: &str,
    show_all_id: egui::Id,
    total: usize,
    page_size: usize,
) {
    if total <= page_size {
        return;
    }
    let show_all = ui.ctx().data(|d| d.get_temp::<bool>(show_all_id).unwrap_or(false));
    let label = if show_all {
        tr(lang, "Thu gọn").to_string()
    } else {
        format!("{} ({})", tr(lang, "Xem thêm"), total - page_size)
    };
    if ui
        .add(
            Button::new(RichText::new(label).size(theme::scaled_size(12.0)).color(pal.accent_blue))
                .fill(Color32::TRANSPARENT)
                .frame(false),
        )
        .on_hover_cursor(CursorIcon::PointingHand)
        .clicked()
    {
        ui.ctx().data_mut(|d| d.insert_temp(show_all_id, !show_all));
    }
}

fn draw_pinned_pill_badge(ui: &mut egui::Ui, pal: &ZaloPalette, lang: &str) {
    draw_inline_pill_badge(
        ui,
        tr(lang, "Đã ghim"),
        10.5,
        false,
        pal.pin_amber,
        pal.pin_amber.gamma_multiply(0.16),
        6,
        6.0,
        1.0,
    );
}

fn draw_board_notes_tab(
    ui: &mut egui::Ui,
    state: &mut AppState,
    runtime: &RuntimeHandle,
    pal: &ZaloPalette,
    thread: &ThreadKey,
    board_topics: &[zalo_proto::models::BoardTopic],
    pinned_topics: &[zalo_proto::models::PinnedTopicItem],
) {
    let lang = state.settings.ui_language.clone();
    let notes: Vec<_> = board_topics
        .iter()
        .filter(|t| t.topic_type == 0 || t.topic_type == 1)
        .collect();
    if notes.is_empty() {
        draw_empty_media_label(ui, pal, tr(&lang, "Chưa có ghi chú nào"));
        return;
    }

    let tmap_key = AppState::thread_map_key(&thread.thread_id, thread.thread_type);
    let show_all_id = egui::Id::unique(("drawer_notes_all", &tmap_key));
    let total = notes.len();
    let limit = board_list_limit(ui, show_all_id, total, 20);

    for topic in notes.into_iter().take(limit) {
        ui.push_id(("board_note", &topic.id), |ui| {
            let title = parse_board_text(&topic.params, tr(&lang, "Ghi chú nhóm"));
            let creator = if topic.creator_id.is_empty() {
                String::new()
            } else {
                state.user_display_label(&topic.creator_id, &topic.creator_id)
            };
            let pinned_match = pinned_topics.iter().find(|p| p.id == topic.id);
            let is_pinned = pinned_match.is_some();

            Frame::new()
                .fill(pal.input_bg)
                .corner_radius(CornerRadius::same(8))
                .inner_margin(Margin::symmetric(10, 8))
                .stroke(Stroke::new(1.0, pal.border))
                .show(ui, |ui| {
                    ui.set_width(ui.available_width());
                    ui.horizontal(|ui| {
                        let w = (ui.available_width() - 82.0).max(80.0);
                        ui.allocate_ui_with_layout(
                            Vec2::new(w, 0.0),
                            Layout::top_down(Align::LEFT),
                            |ui| {
                                ui.add(
                                    Label::new(
                                        RichText::new(&title)
                                            .size(theme::scaled_size(12.5))
                                            .color(pal.text_primary),
                                    )
                                    .selectable(false)
                                    .wrap(),
                                );
                                if is_pinned || !creator.is_empty() {
                                    ui.horizontal_wrapped(|ui| {
                                        ui.spacing_mut().item_spacing = egui::vec2(6.0, 2.0);
                                        if is_pinned {
                                            draw_pinned_pill_badge(ui, pal, &lang);
                                        }
                                        if !creator.is_empty() {
                                            ui.label(
                                                RichText::new(format!("{} {creator}", tr(&lang, "Bởi")))
                                                    .size(theme::scaled_size(11.0))
                                                    .color(pal.text_muted),
                                            );
                                        }
                                    });
                                }
                            },
                        );
                        if !topic.id.is_empty() {
                            ui.with_layout(Layout::right_to_left(Align::TOP), |ui| {
                                ui.spacing_mut().item_spacing.x = 2.0;
                                if icons::icon_button(
                                    ui,
                                    Vec2::splat(24.0),
                                    13.0,
                                    IconKind::Trash,
                                    pal.text_muted,
                                    Color32::TRANSPARENT,
                                    pal.hover_bg,
                                    pal.selected_bg,
                                    false,
                                    6.0,
                                    tr(&lang, "Xóa ghi chú"),
                                )
                                .clicked()
                                {
                                    state.modal = ModalKind::Confirm(ConfirmAction::DeleteBoardItem {
                                        thread: thread.clone(),
                                        topic_id: topic.id.clone(),
                                        is_reminder: false,
                                    });
                                }
                                if icons::icon_button(
                                    ui,
                                    Vec2::splat(24.0),
                                    13.0,
                                    IconKind::Edit,
                                    pal.text_muted,
                                    Color32::TRANSPARENT,
                                    pal.hover_bg,
                                    pal.selected_bg,
                                    false,
                                    6.0,
                                    tr(&lang, "Sửa ghi chú"),
                                )
                                .clicked()
                                {
                                    let (date_str, time_str) = default_reminder_date_time(1);
                                    state.modal = ModalKind::CreateBoardItem {
                                        thread: thread.clone(),
                                        is_reminder: false,
                                        title: title.clone(),
                                        hours_from_now: 1,
                                        repeat: 0,
                                        pin: is_pinned,
                                        edit_topic_id: Some(topic.id.clone()),
                                        date_str,
                                        time_str,
                                    };
                                }
                                if icons::icon_button(
                                    ui,
                                    Vec2::splat(24.0),
                                    13.0,
                                    IconKind::Pin,
                                    if is_pinned { pal.pin_amber } else { pal.text_muted },
                                    Color32::TRANSPARENT,
                                    pal.hover_bg,
                                    pal.selected_bg,
                                    false,
                                    6.0,
                                    if is_pinned {
                                        tr(&lang, "Bỏ ghim")
                                    } else {
                                        tr(&lang, "Ghim lên bảng tin")
                                    },
                                )
                                .clicked()
                                {
                                    if let Some(p) = pinned_match {
                                        runtime.send(UiCommand::UnpinTopic {
                                            thread: thread.clone(),
                                            topic_id: p.id.clone(),
                                            topic_type: p.topic_type,
                                        });
                                    } else {
                                        runtime.send(UiCommand::PinBoardTopic {
                                            thread: thread.clone(),
                                            topic_id: topic.id.clone(),
                                            topic_type: topic.topic_type,
                                        });
                                    }
                                }
                            });
                        }
                    });
                });
            ui.add_space(6.0);
        });
    }
    draw_board_limit_toggle(ui, pal, &lang, show_all_id, total, 20);
}

fn extract_poll_id_from_params(raw_params: &str) -> Option<i64> {
    serde_json::from_str::<serde_json::Value>(raw_params)
        .ok()
        .and_then(|v| {
            v.get("poll_id")
                .or_else(|| v.get("pollId"))
                .and_then(|n| {
                    n.as_i64()
                        .or_else(|| n.as_str().and_then(|s| s.trim().parse::<i64>().ok()))
                })
        })
        .filter(|id| *id > 0)
}

const MAX_POLL_OPTIONS: usize = 30;
const MAX_POLL_OPTION_LEN: usize = 120;

fn normalize_poll_expired_ms(expired_time: i64) -> i64 {
    if expired_time > 0 && expired_time < 10_000_000_000 {
        expired_time.saturating_mul(1000)
    } else {
        expired_time
    }
}

fn is_poll_closed_at(detail: &zalo_proto::models::PollDetail, now_ms: i64) -> bool {
    let expired_ms = normalize_poll_expired_ms(detail.expired_time);
    detail.is_closed || (expired_ms > 0 && now_ms >= expired_ms)
}

fn poll_user_voted(detail: &zalo_proto::models::PollDetail, self_uid: &str) -> bool {
    detail.options.iter().any(|o| {
        o.voted || (!self_uid.is_empty() && o.voters.iter().any(|v| v == self_uid))
    })
}

fn is_e2ee_thread_active(state: &AppState, thread: &ThreadKey) -> bool {
    match thread.thread_type {
        ThreadType::User => {
            (state.send2me_id.is_empty() || thread.thread_id != state.send2me_id)
                && state.e2ee.is_thread_enabled(&thread.thread_id, false)
                && !state.e2ee.is_thread_waiting(&thread.thread_id, false)
        }
        ThreadType::Group => {
            state.e2ee.is_thread_enabled(&thread.thread_id, true)
                && !state.e2ee.is_thread_waiting(&thread.thread_id, true)
        }
    }
}

fn draw_board_polls_tab(
    ui: &mut egui::Ui,
    state: &mut AppState,
    runtime: &RuntimeHandle,
    pal: &ZaloPalette,
    thread: &ThreadKey,
    board_topics: &[zalo_proto::models::BoardTopic],
    pinned_topics: &[zalo_proto::models::PinnedTopicItem],
) {
    let lang = state.settings.ui_language.clone();
    let (_, has_poll_perm) = group_board_permissions(state, &thread.thread_id);
    let e2ee_active = is_e2ee_thread_active(state, thread);
    let can_create_poll = has_poll_perm && !e2ee_active;
    let create_poll_lbl = tr(&lang, "+ Tạo bình chọn mới");
    let disabled_tip = if e2ee_active {
        tr(&lang, "Chưa hỗ trợ trong hội thoại mã hóa đầu cuối")
    } else {
        tr(&lang, "Chỉ trưởng/phó nhóm mới có thể tạo bình chọn")
    };
    let create_poll_resp = ui
        .add_enabled(
            can_create_poll,
            Button::new(
                RichText::new(create_poll_lbl)
                    .size(theme::scaled_size(12.5))
                    .color(if can_create_poll { pal.accent_blue } else { pal.text_muted }),
            ),
        )
        .on_hover_cursor(if can_create_poll {
            CursorIcon::PointingHand
        } else {
            CursorIcon::NotAllowed
        })
        .on_disabled_hover_text(disabled_tip);
    create_poll_resp.widget_info(|| {
        egui::WidgetInfo::labeled(egui::Role::Button, can_create_poll, create_poll_lbl)
    });
    if create_poll_resp.clicked() && can_create_poll {
        state.modal = ModalKind::CreatePoll {
            group_id: thread.thread_id.clone(),
            question: String::new(),
            options: vec![String::new(), String::new()],
            allow_multi: true,
            allow_add_option: false,
            anonymous: false,
            expired_days: 0,
            is_hide_vote_preview: false,
            pin_to_board: false,
        };
    }
    ui.add_space(6.0);

    type BoardPollEntry = (i64, String, i64, bool, bool, Option<String>, Option<i64>, Option<String>);
    let now_ms = chrono::Utc::now().timestamp_millis();
    let tmap_key = AppState::thread_map_key(&thread.thread_id, thread.thread_type);
    let mut poll_items: Vec<BoardPollEntry> = Vec::new();
    let mut seen_polls = HashSet::new();
    let topic_id_for_poll = |pid: i64| -> Option<String> {
        board_topics
            .iter()
            .find(|t| t.topic_type == 3 && extract_poll_id_from_params(&t.params) == Some(pid))
            .map(|t| t.id.clone())
            .filter(|id| !id.is_empty())
    };
    if let Some(msgs) = state.messages_by_thread.get(&tmap_key) {
        for m in msgs.iter().rev() {
            if m.is_deleted || m.is_recalled {
                continue;
            }
            let att = parse_message_attachment(m);
            if att.kind == AttachmentRenderKind::Poll
                && att.poll_id > 0
                && seen_polls.insert(att.poll_id)
            {
                let detail = state.poll_details.get(&att.poll_id);
                let q = detail
                    .map(|d| d.question.clone())
                    .filter(|s| !s.is_empty())
                    .unwrap_or_else(|| {
                        if att.title.is_empty() {
                            tr(&lang, "Bình chọn nhóm").to_string()
                        } else {
                            att.title.clone()
                        }
                    });
                let votes = detail.map(|d| d.num_vote).unwrap_or(0);
                let closed = detail.is_some_and(|d| is_poll_closed_at(d, now_ms));
                let hide_results = detail.is_some_and(|d| {
                    d.is_hide_vote_preview
                        && !poll_user_voted(d, &state.self_uid)
                        && !d.joined
                        && !closed
                });
                let mid = if !m.msg_id.is_empty() {
                    Some(m.msg_id.clone())
                } else if !m.cli_msg_id.is_empty() {
                    Some(m.cli_msg_id.clone())
                } else {
                    None
                };
                let cli_id = m.cli_msg_id.parse::<i64>().ok();
                poll_items.push((
                    att.poll_id,
                    q,
                    votes,
                    closed,
                    hide_results,
                    mid,
                    cli_id,
                    topic_id_for_poll(att.poll_id),
                ));
            }
        }
    }

    for topic in board_topics.iter().filter(|t| t.topic_type == 3) {
        let parsed = serde_json::from_str::<serde_json::Value>(&topic.params).ok();
        let pid = extract_poll_id_from_params(&topic.params).unwrap_or(0);
        if pid == 0 || seen_polls.insert(pid) {
            let detail = state.poll_details.get(&pid);
            let title = detail
                .map(|d| d.question.clone())
                .filter(|s| !s.is_empty())
                .unwrap_or_else(|| parse_board_text(&topic.params, tr(&lang, "Bình chọn nhóm")));
            let votes = detail.map(|d| d.num_vote).unwrap_or(0);
            let closed = detail.is_some_and(|d| is_poll_closed_at(d, now_ms));
            let hide_results = detail.is_some_and(|d| {
                d.is_hide_vote_preview
                    && !poll_user_voted(d, &state.self_uid)
                    && !d.joined
                    && !closed
            });
            let (mid, cli_id) = extract_board_jump_ids(parsed.as_ref());
            let tid = (!topic.id.is_empty()).then(|| topic.id.clone());
            poll_items.push((pid, title, votes, closed, hide_results, mid, cli_id, tid));
        }
    }

    if poll_items.is_empty() {
        draw_empty_media_label(ui, pal, tr(&lang, "Chưa có bình chọn nào"));
        return;
    }

    let autofetch_key = egui::Id::unique(("drawer_poll_autofetch", &tmap_key));
    let mut autofetched = ui
        .ctx()
        .data(|d| d.get_temp::<HashSet<i64>>(autofetch_key).unwrap_or_default());

    let show_all_id = egui::Id::unique(("drawer_polls_all", &tmap_key));
    let total = poll_items.len();
    let limit = board_list_limit(ui, show_all_id, total, 20);

    for &(pid, ..) in poll_items.iter().take(limit) {
        if pid > 0
            && !state.poll_details.contains_key(&pid)
            && !state.is_poll_failed_cooldown(pid, now_ms)
            && autofetched.insert(pid)
        {
            runtime.send(UiCommand::FetchPollDetail(pid));
        }
    }
    ui.ctx()
        .data_mut(|d| d.insert_temp(autofetch_key, autofetched));

    let preview_id_key = egui::Id::unique(("drawer_poll_preview_id", &tmap_key));
    let mut expanded_poll_id = ui
        .ctx()
        .data(|d| d.get_temp::<Option<i64>>(preview_id_key).unwrap_or(None));

    for (idx, (pid, question, votes, closed, hide_results, mid, cli_id, topic_id)) in
        poll_items.into_iter().take(limit).enumerate()
    {
        ui.push_id(("board_poll", idx, pid), |ui| {
            let status = if closed {
                tr(&lang, "Đã kết thúc")
            } else if hide_results {
                tr(&lang, "Ẩn kết quả")
            } else if votes > 0 {
                tr(&lang, "Đang mở")
            } else {
                tr(&lang, "Bình chọn")
            };
            let sub = if hide_results {
                status.to_string()
            } else if votes > 0 {
                format!("{votes} {} • {status}", tr(&lang, "lượt bình chọn"))
            } else {
                status.to_string()
            };
            let resp = draw_media_row_card(
                ui,
                pal,
                IconKind::Poll,
                pal.accent_blue,
                &question,
                &sub,
            );
            if resp.clicked() && pid > 0 {
                if !state.poll_details.contains_key(&pid)
                    && !state.is_poll_failed_cooldown(pid, now_ms)
                {
                    runtime.send(UiCommand::FetchPollDetail(pid));
                }
                expanded_poll_id = if expanded_poll_id == Some(pid) {
                    None
                } else {
                    Some(pid)
                };
                ui.ctx()
                    .data_mut(|d| d.insert_temp(preview_id_key, expanded_poll_id));
            }
            if mid.is_some() || cli_id.is_some() {
                ui.horizontal(|ui| {
                    if ui
                        .add(
                            Button::new(
                                RichText::new(tr(&lang, "Xem trong chat"))
                                    .size(theme::scaled_size(11.5))
                                    .color(pal.accent_blue),
                            )
                            .fill(Color32::TRANSPARENT)
                            .frame(false),
                        )
                        .on_hover_cursor(CursorIcon::PointingHand)
                        .clicked()
                    {
                        jump_to_thread_message(state, runtime, thread, mid.as_deref(), cli_id);
                    }
                });
            }
            if pid > 0 && expanded_poll_id == Some(pid) {
                ui.add_space(4.0);
                draw_inline_poll_preview(
                    ui,
                    state,
                    runtime,
                    pal,
                    thread,
                    pid,
                    topic_id.as_deref(),
                    mid.as_deref(),
                    cli_id,
                    pinned_topics,
                );
            }
            ui.add_space(6.0);
        });
    }
    draw_board_limit_toggle(ui, pal, &lang, show_all_id, total, 20);
}

#[allow(clippy::too_many_arguments)]
fn draw_inline_poll_preview(
    ui: &mut egui::Ui,
    state: &mut AppState,
    runtime: &RuntimeHandle,
    pal: &ZaloPalette,
    thread: &ThreadKey,
    poll_id: i64,
    topic_id: Option<&str>,
    msg_id: Option<&str>,
    cli_msg_id: Option<i64>,
    pinned_topics: &[zalo_proto::models::PinnedTopicItem],
) {
    let lang = state.settings.ui_language.clone();
    Frame::new()
        .fill(pal.card_bg)
        .corner_radius(CornerRadius::same(8))
        .inner_margin(Margin::symmetric(10, 8))
        .stroke(Stroke::new(1.0, pal.border))
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            let Some(detail) = state.poll_details.get(&poll_id).cloned() else {
                ui.horizontal(|ui| {
                    ui.spinner();
                    ui.label(
                        RichText::new(tr(&lang, "Đang tải chi tiết bình chọn..."))
                            .size(theme::scaled_size(12.0))
                            .color(pal.text_muted),
                    );
                });
                return;
            };
            let now_ms = chrono::Utc::now().timestamp_millis();
            let expired_ms = normalize_poll_expired_ms(detail.expired_time);
            let is_closed = is_poll_closed_at(&detail, now_ms);
            if expired_ms > 0
                && let Some(dt) = chrono::DateTime::from_timestamp_millis(expired_ms)
            {
                let when = dt.with_timezone(&chrono::Local).format("%d/%m/%Y %H:%M");
                let prefix = if is_closed {
                    tr(&lang, "Đã kết thúc")
                } else {
                    tr(&lang, "Hết hạn")
                };
                ui.label(
                    RichText::new(format!("{prefix}: {when}"))
                        .size(theme::scaled_size(11.0))
                        .color(pal.text_muted),
                );
                ui.add_space(4.0);
            }

            let total_votes = detail
                .options
                .iter()
                .map(|o| o.votes.max(0))
                .sum::<i64>()
                .max(detail.num_vote)
                .max(1);
            let user_voted = poll_user_voted(&detail, &state.self_uid);
            let hide_results =
                detail.is_hide_vote_preview && !user_voted && !detail.joined && !is_closed;
            let vote_locked =
                is_closed || (detail.is_hide_vote_preview && (detail.joined || user_voted));
            let current_voted_ids: Vec<i64> = detail
                .options
                .iter()
                .filter(|o| {
                    o.voted || (!state.self_uid.is_empty() && o.voters.contains(&state.self_uid))
                })
                .map(|o| o.option_id)
                .collect();
            for opt in &detail.options {
                let is_selected = opt.voted
                    || (!state.self_uid.is_empty() && opt.voters.contains(&state.self_uid));
                let pct = if hide_results {
                    0.0
                } else {
                    (opt.votes.max(0) as f32 / total_votes as f32).clamp(0.0, 1.0)
                };
                let chosen_txt = tr(&lang, "Đã chọn");
                let label = if hide_results {
                    if is_selected {
                        format!("{} • {chosen_txt}", opt.content)
                    } else {
                        opt.content.clone()
                    }
                } else if is_selected {
                    format!("{} ({}) • {chosen_txt}", opt.content, opt.votes.max(0))
                } else {
                    format!("{} ({})", opt.content, opt.votes.max(0))
                };
                let btn = theme::action_button(
                    ui,
                    !vote_locked,
                    Button::new(
                        RichText::new(label)
                            .size(theme::scaled_size(12.0))
                            .color(if is_selected {
                                pal.accent_blue
                            } else {
                                pal.text_primary
                            }),
                    )
                    .fill(if is_selected {
                        pal.selected_bg
                    } else {
                        pal.input_bg
                    })
                    .stroke(Stroke::new(
                        1.0,
                        if is_selected {
                            pal.accent_blue
                        } else {
                            pal.border
                        },
                    ))
                    .corner_radius(CornerRadius::same(6))
                    .min_size(Vec2::new(ui.available_width(), 26.0)),
                );
                if ui.is_rect_visible(btn.rect) && pct > 0.0 {
                    let bar_rect = Rect::from_min_max(
                        btn.rect.left_top(),
                        Pos2::new(
                            btn.rect.left() + btn.rect.width() * pct,
                            btn.rect.bottom(),
                        ),
                    );
                    ui.painter().rect_filled(
                        bar_rect,
                        CornerRadius::same(6),
                        pal.accent_blue.gamma_multiply(0.10),
                    );
                }
                if btn.clicked() && !vote_locked {
                    let already_voted = current_voted_ids.contains(&opt.option_id);
                    let mut next_ids: Vec<i64> = if detail.allow_multi_choices {
                        current_voted_ids.clone()
                    } else {
                        Vec::new()
                    };
                    if already_voted {
                        next_ids.retain(|id| *id != opt.option_id);
                    } else {
                        next_ids.push(opt.option_id);
                    }
                    runtime.send(UiCommand::VotePoll {
                        group_id: thread.thread_id.clone(),
                        poll_id,
                        option_ids: next_ids,
                    });
                }
                ui.add_space(4.0);
            }

            if !vote_locked && detail.allow_add_new_option {
                if detail.options.len() >= MAX_POLL_OPTIONS {
                    ui.label(
                        RichText::new(tr(&lang, "Đã đạt tối đa 30 lựa chọn"))
                            .size(theme::scaled_size(11.5))
                            .color(pal.text_muted),
                    );
                    ui.add_space(4.0);
                } else {
                    let add_key = egui::Id::unique(("drawer_poll_add_opt", poll_id));
                    let mut draft = ui
                        .ctx()
                        .data(|d| d.get_temp::<String>(add_key).unwrap_or_default());
                    let mut submit = false;
                    ui.horizontal(|ui| {
                        let input_w = (ui.available_width() - 56.0).max(80.0);
                        let resp = ui.add_sized(
                            Vec2::new(input_w, 26.0),
                            TextEdit::singleline(&mut draft)
                                .char_limit(MAX_POLL_OPTION_LEN)
                                .hint_text(tr(&lang, "Thêm lựa chọn..."))
                                .margin(Margin::symmetric(8, 4)),
                        );
                        if resp.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter)) {
                            submit = true;
                        }
                        let trimmed_non_empty = !draft.trim().is_empty();
                        if theme::action_button(
                            ui,
                            trimmed_non_empty,
                            Button::new(
                                RichText::new(tr(&lang, "Thêm"))
                                    .size(theme::scaled_size(11.5))
                                    .color(Color32::WHITE),
                            )
                            .fill(if trimmed_non_empty {
                                pal.primary_btn_bg
                            } else {
                                pal.input_bg
                            })
                            .corner_radius(CornerRadius::same(6))
                            .min_size(Vec2::new(48.0, 26.0)),
                        )
                        .clicked()
                        {
                            submit = true;
                        }
                    });
                    if submit {
                        let trimmed = draft.trim().to_string();
                        if !trimmed.is_empty() {
                            if detail.options.len() >= MAX_POLL_OPTIONS {
                                state.show_toast(tr(&lang, "Đã đạt tối đa 30 lựa chọn"), true);
                            } else if trimmed.chars().count() > MAX_POLL_OPTION_LEN {
                                state.show_toast(tr(&lang, "Lựa chọn tối đa 120 ký tự"), true);
                            } else {
                                let lower = trimmed.to_lowercase();
                                let is_duplicate = detail
                                    .options
                                    .iter()
                                    .any(|o| o.content.trim().to_lowercase() == lower);
                                if is_duplicate {
                                    state.show_toast(tr(&lang, "Lựa chọn này đã tồn tại"), true);
                                } else {
                                    runtime.send(UiCommand::AddPollOptions {
                                        group_id: thread.thread_id.clone(),
                                        poll_id,
                                        options: vec![trimmed],
                                        vote_option_ids: current_voted_ids,
                                    });
                                    draft.clear();
                                }
                            }
                        }
                    }
                    ui.ctx().data_mut(|d| d.insert_temp(add_key, draft));
                    ui.add_space(4.0);
                }
            }

            let is_group_admin = state.groups.get(&thread.thread_id).is_some_and(|g| {
                !state.self_uid.is_empty()
                    && (g.creator_id == state.self_uid || g.admin_ids.contains(&state.self_uid))
            });
            let can_lock = !is_closed
                && (is_group_admin
                    || (!state.self_uid.is_empty() && detail.creator == state.self_uid));

            let pinned_match = pinned_topics.iter().find(|p| {
                topic_id.is_some_and(|tid| p.id == tid)
                    || (p.topic_type == 3 && extract_poll_id_from_params(&p.params) == Some(poll_id))
            });

            ui.horizontal_wrapped(|ui| {
                ui.spacing_mut().item_spacing = egui::vec2(6.0, 4.0);
                if ui
                    .add(
                        Button::new(RichText::new(tr(&lang, "Chia sẻ")).size(theme::scaled_size(11.5)).color(pal.text_primary))
                            .fill(pal.input_bg)
                            .stroke(Stroke::new(1.0, pal.border))
                            .corner_radius(CornerRadius::same(6)),
                    )
                    .on_hover_cursor(CursorIcon::PointingHand)
                    .clicked()
                {
                    runtime.send(UiCommand::SharePoll { poll_id });
                }

                if let Some(p) = pinned_match {
                    if ui
                        .add(
                            Button::new(RichText::new(tr(&lang, "Bỏ ghim")).size(theme::scaled_size(11.5)).color(pal.pin_amber))
                                .fill(pal.pin_amber.gamma_multiply(0.14))
                                .stroke(Stroke::new(1.0, pal.pin_amber))
                                .corner_radius(CornerRadius::same(6)),
                        )
                        .on_hover_cursor(CursorIcon::PointingHand)
                        .clicked()
                    {
                        runtime.send(UiCommand::UnpinTopic {
                            thread: thread.clone(),
                            topic_id: p.id.clone(),
                            topic_type: p.topic_type,
                        });
                    }
                } else if let Some(tid) = topic_id {
                    if ui
                        .add(
                            Button::new(RichText::new(tr(&lang, "Ghim")).size(theme::scaled_size(11.5)).color(pal.text_primary))
                                .fill(pal.input_bg)
                                .stroke(Stroke::new(1.0, pal.border))
                                .corner_radius(CornerRadius::same(6)),
                        )
                        .on_hover_cursor(CursorIcon::PointingHand)
                        .clicked()
                    {
                        runtime.send(UiCommand::PinBoardTopic {
                            thread: thread.clone(),
                            topic_id: tid.to_string(),
                            topic_type: 3,
                        });
                    }
                } else if let Some(msg) = msg_id
                    .and_then(|mid| find_thread_message_by_id(state, thread, mid))
                    .or_else(|| {
                        cli_msg_id.and_then(|cid| {
                            find_thread_message_by_id(state, thread, &cid.to_string())
                        })
                    })
                    && ui
                        .add(
                            Button::new(RichText::new(tr(&lang, "Ghim")).size(theme::scaled_size(11.5)).color(pal.text_primary))
                                .fill(pal.input_bg)
                                .stroke(Stroke::new(1.0, pal.border))
                                .corner_radius(CornerRadius::same(6)),
                        )
                        .on_hover_cursor(CursorIcon::PointingHand)
                        .clicked()
                {
                    runtime.send(UiCommand::PinMessage {
                        thread: thread.clone(),
                        msg,
                    });
                }

                if can_lock
                    && ui
                        .add(
                            Button::new(
                                RichText::new(tr(&lang, "Khóa bình chọn"))
                                    .size(theme::scaled_size(11.5))
                                    .color(pal.danger_red),
                            )
                            .fill(pal.input_bg)
                            .stroke(Stroke::new(1.0, pal.danger_red.gamma_multiply(0.45)))
                            .corner_radius(CornerRadius::same(6)),
                        )
                        .on_hover_cursor(CursorIcon::PointingHand)
                        .clicked()
                {
                    runtime.send(UiCommand::LockPoll(poll_id));
                }

                if !detail.is_anonymous
                    && !hide_results
                    && ui
                        .add(
                            Button::new(
                                RichText::new(tr(&lang, "Xem người bình chọn"))
                                    .size(theme::scaled_size(11.5))
                                    .color(pal.accent_blue),
                            )
                            .fill(pal.selected_bg)
                            .stroke(Stroke::new(1.0, pal.border))
                            .corner_radius(CornerRadius::same(6)),
                        )
                        .on_hover_cursor(CursorIcon::PointingHand)
                        .clicked()
                {
                    state.modal = ModalKind::PollVoters {
                        group_id: thread.thread_id.clone(),
                        poll_id,
                    };
                }
            });
        });
}

fn draw_board_pinned_tab(
    ui: &mut egui::Ui,
    state: &mut AppState,
    runtime: &RuntimeHandle,
    pal: &ZaloPalette,
    thread: &ThreadKey,
    pinned_topics: &[zalo_proto::models::PinnedTopicItem],
) {
    let lang = state.settings.ui_language.clone();
    if pinned_topics.is_empty() {
        draw_empty_media_label(ui, pal, tr(&lang, "Chưa có nội dung nào được ghim"));
        return;
    }

    for (idx, topic) in pinned_topics.iter().take(25).enumerate() {
        ui.push_id(("board_pinned", idx, &topic.id), |ui| {
            let summary = format_board_topic_summary(topic);
            let kind_label = tr(
                &lang,
                match topic.topic_type {
                    0 => "Ghi chú",
                    1 => "Liên kết",
                    2 => "Tin nhắn",
                    3 => "Bình chọn",
                    4 => "Nhắc hẹn",
                    _ => "Đã ghim",
                },
            );
            let creator = if topic.creator_id.is_empty() {
                String::new()
            } else {
                state.user_display_label(&topic.creator_id, &topic.creator_id)
            };
            let (mid, cli_id) = pinned_topic_jump_ids(topic);
            let can_jump = mid.is_some() || cli_id.is_some();

            Frame::new()
                .fill(pal.input_bg)
                .corner_radius(CornerRadius::same(8))
                .inner_margin(Margin::symmetric(10, 8))
                .stroke(Stroke::new(1.0, pal.border))
                .show(ui, |ui| {
                    ui.set_width(ui.available_width());
                    ui.horizontal(|ui| {
                        let w = (ui.available_width() - 30.0).max(80.0);
                        let content_resp = ui.allocate_ui_with_layout(
                            Vec2::new(w, 0.0),
                            Layout::top_down(Align::LEFT),
                            |ui| {
                                ui.label(
                                    RichText::new(kind_label)
                                        .size(theme::scaled_size(11.0))
                                        .color(pal.accent_blue),
                                );
                                let lbl = ui.add(
                                    Label::new(
                                        RichText::new(&summary)
                                            .size(theme::scaled_size(12.5))
                                            .color(pal.text_primary),
                                    )
                                    .sense(if can_jump { Sense::click() } else { Sense::hover() })
                                    .selectable(false)
                                    .wrap(),
                                );
                                if !creator.is_empty() {
                                    ui.label(
                                        RichText::new(format!("{} {creator}", tr(&lang, "Bởi")))
                                            .size(theme::scaled_size(11.0))
                                            .color(pal.text_muted),
                                    );
                                }
                                lbl
                            },
                        );
                        let jump_clicked = can_jump
                            && (content_resp.inner.clicked() || content_resp.response.clicked());
                        if can_jump {
                            let _ = content_resp
                                .inner
                                .on_hover_cursor(CursorIcon::PointingHand)
                                .on_hover_text(tr(&lang, "Đi tới tin nhắn"));
                        }
                        if jump_clicked {
                            jump_to_thread_message(
                                state,
                                runtime,
                                thread,
                                mid.as_deref(),
                                cli_id,
                            );
                        }
                        if !topic.id.is_empty()
                            && icons::icon_button(
                                ui,
                                Vec2::splat(24.0),
                                13.0,
                                IconKind::Pin,
                                pal.pin_amber,
                                Color32::TRANSPARENT,
                                pal.hover_bg,
                                pal.selected_bg,
                                false,
                                6.0,
                                tr(&lang, "Bỏ ghim"),
                            )
                            .clicked()
                        {
                            runtime.send(UiCommand::UnpinTopic {
                                thread: thread.clone(),
                                topic_id: topic.id.clone(),
                                topic_type: topic.topic_type,
                            });
                        }
                    });
                });
            ui.add_space(6.0);
        });
    }
}

fn extract_board_jump_ids(val: Option<&serde_json::Value>) -> (Option<String>, Option<i64>) {
    let Some(v) = val else {
        return (None, None);
    };
    let msg_id = ["msgId", "globalMsgId", "msg_id"]
        .iter()
        .find_map(|k| v.get(*k))
        .and_then(|item| match item {
            serde_json::Value::String(s) => {
                let t = s.trim();
                (!t.is_empty() && t != "0").then(|| t.to_string())
            }
            serde_json::Value::Number(n) => {
                let s = n.to_string();
                (s != "0").then_some(s)
            }
            _ => None,
        });
    let cli_id = ["cliMsgId", "cli_msg_id"]
        .iter()
        .find_map(|k| v.get(*k))
        .and_then(|item| {
            item.as_i64()
                .or_else(|| item.as_str().and_then(|s| s.trim().parse::<i64>().ok()))
        });
    (msg_id, cli_id)
}

fn draw_reminder_card(
    ui: &mut egui::Ui,
    state: &mut AppState,
    runtime: &RuntimeHandle,
    pal: &ZaloPalette,
    thread: &ThreadKey,
    rem: &zalo_proto::models::ReminderItem,
    is_group: bool,
) {
    let lang = state.settings.ui_language.clone();
    let title = parse_board_text(&rem.params, tr(&lang, "Nhắc hẹn"));
    let when_str = format_reminder_time(rem.start_time);
    let repeat_badge = format_reminder_repeat(rem.repeat);
    let creator = if rem.creator_id.is_empty() {
        String::new()
    } else {
        state.user_display_label(&rem.creator_id, &rem.creator_id)
    };
    let join_count = extract_reminder_participant_count(rem);
    if is_group && !rem.id.is_empty() {
        let rem_req_id = ui.make_persistent_id(("drawer_rem_resp_loaded", &rem.id));
        if !state.reminder_responses.contains_key(&rem.id)
            && !ui.ctx().data(|d| d.get_temp::<bool>(rem_req_id).unwrap_or(false))
        {
            ui.ctx().data_mut(|d| d.insert_temp(rem_req_id, true));
            runtime.send(UiCommand::LoadReminderResponses {
                event_id: rem.id.clone(),
            });
        }
    }
    let responses = state.reminder_responses.get(&rem.id).cloned();
    let tmap_key = AppState::thread_map_key(&thread.thread_id, thread.thread_type);
    let pinned_match = state
        .pinned_topics_by_thread
        .get(&tmap_key)
        .and_then(|list| list.iter().find(|p| p.id == rem.id))
        .cloned();
    let is_pinned = pinned_match.is_some();
    let rem_params_val = serde_json::from_str::<serde_json::Value>(&rem.params).ok();
    let (jump_mid, jump_cli_id) = extract_board_jump_ids(rem_params_val.as_ref());

    Frame::new()
        .fill(pal.input_bg)
        .corner_radius(CornerRadius::same(8))
        .inner_margin(Margin::symmetric(10, 8))
        .stroke(Stroke::new(1.0, pal.border))
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.horizontal(|ui| {
                let right_reserve = if is_group { 82.0 } else { 56.0 };
                let w = (ui.available_width() - right_reserve).max(80.0);
                ui.allocate_ui_with_layout(
                    Vec2::new(w, 0.0),
                    Layout::top_down(Align::LEFT),
                    |ui| {
                        ui.add(
                            Label::new(theme::semibold(&title, 12.5, pal.text_primary))
                                .selectable(false)
                                .wrap(),
                        );
                        ui.horizontal_wrapped(|ui| {
                            ui.spacing_mut().item_spacing = egui::vec2(6.0, 2.0);
                            if !when_str.is_empty() {
                                ui.label(
                                    RichText::new(when_str)
                                        .size(theme::scaled_size(11.5))
                                        .color(pal.reminder_accent),
                                );
                            }
                            if is_pinned {
                                draw_pinned_pill_badge(ui, pal, &lang);
                            }
                            if let Some(rep) = repeat_badge {
                                draw_inline_pill_badge(
                                    ui,
                                    tr(&lang, rep),
                                    10.5,
                                    false,
                                    pal.accent_blue,
                                    pal.selected_bg,
                                    6,
                                    6.0,
                                    1.0,
                                );
                            }
                        });
                        let mut meta_parts = Vec::new();
                        if !creator.is_empty() {
                            meta_parts.push(format!("{} {creator}", tr(&lang, "Tạo bởi")));
                        }
                        if responses.is_none() && join_count > 0 {
                            meta_parts.push(format!("{join_count} {}", tr(&lang, "người tham gia")));
                        }
                        if !meta_parts.is_empty() {
                            ui.label(
                                RichText::new(meta_parts.join(" • "))
                                    .size(theme::scaled_size(11.0))
                                    .color(pal.text_muted),
                            );
                        }
                        if is_group && let Some((accept_uids, reject_uids)) = responses.as_ref() {
                            let exp_id =
                                ui.make_persistent_id(("drawer_rem_resp_expanded", &rem.id));
                            let mut exp =
                                ui.ctx().data(|d| d.get_temp::<bool>(exp_id).unwrap_or(false));
                            let summary = format!(
                                "{} {} · {} {}",
                                accept_uids.len(),
                                tr(&lang, "tham gia"),
                                reject_uids.len(),
                                tr(&lang, "từ chối")
                            );
                            let toggle_resp = ui
                                .horizontal(|ui| {
                                    ui.spacing_mut().item_spacing.x = 4.0;
                                    let lbl = ui.add(
                                        Label::new(
                                            RichText::new(summary)
                                                .size(theme::scaled_size(11.0))
                                                .color(pal.accent_blue),
                                        )
                                        .sense(Sense::click())
                                        .selectable(false),
                                    );
                                    let (ic_r, ic_resp) =
                                        ui.allocate_exact_size(Vec2::splat(14.0), Sense::click());
                                    icons::paint_icon(
                                        ui.painter(),
                                        ic_r.center(),
                                        11.0,
                                        if exp {
                                            IconKind::ChevronDown
                                        } else {
                                            IconKind::ChevronRight
                                        },
                                        pal.accent_blue,
                                    );
                                    lbl | ic_resp
                                })
                                .inner
                                .on_hover_cursor(CursorIcon::PointingHand);
                            if toggle_resp.clicked() {
                                exp = !exp;
                                ui.ctx().data_mut(|d| d.insert_temp(exp_id, exp));
                            }
                            if exp {
                                if accept_uids.is_empty() && reject_uids.is_empty() {
                                    ui.label(
                                        RichText::new(tr(&lang, "Chưa có phản hồi"))
                                            .size(theme::scaled_size(11.0))
                                            .color(pal.text_muted),
                                    );
                                } else {
                                    if !accept_uids.is_empty() {
                                        let names: Vec<String> = accept_uids
                                            .iter()
                                            .map(|u| state.user_display_label(u, u))
                                            .collect();
                                        ui.add(
                                            Label::new(
                                                RichText::new(format!(
                                                    "{}: {}",
                                                    tr(&lang, "Tham gia"),
                                                    names.join(", ")
                                                ))
                                                .size(theme::scaled_size(11.0))
                                                .color(pal.text_secondary),
                                            )
                                            .selectable(false)
                                            .wrap(),
                                        );
                                    }
                                    if !reject_uids.is_empty() {
                                        let names: Vec<String> = reject_uids
                                            .iter()
                                            .map(|u| state.user_display_label(u, u))
                                            .collect();
                                        ui.add(
                                            Label::new(
                                                RichText::new(format!(
                                                    "{}: {}",
                                                    tr(&lang, "Từ chối"),
                                                    names.join(", ")
                                                ))
                                                .size(theme::scaled_size(11.0))
                                                .color(pal.text_muted),
                                            )
                                            .selectable(false)
                                            .wrap(),
                                        );
                                    }
                                }
                            }
                        }
                    },
                );
                if !rem.id.is_empty() {
                    ui.with_layout(Layout::right_to_left(Align::TOP), |ui| {
                        ui.spacing_mut().item_spacing.x = 2.0;
                        if icons::icon_button(
                            ui,
                            Vec2::splat(24.0),
                            13.0,
                            IconKind::Trash,
                            pal.text_muted,
                            Color32::TRANSPARENT,
                            pal.hover_bg,
                            pal.selected_bg,
                            false,
                            6.0,
                            tr(&lang, "Xóa nhắc hẹn"),
                        )
                        .clicked()
                        {
                            state.modal = ModalKind::Confirm(ConfirmAction::DeleteBoardItem {
                                thread: thread.clone(),
                                topic_id: rem.id.clone(),
                                is_reminder: true,
                            });
                        }
                        if icons::icon_button(
                            ui,
                            Vec2::splat(24.0),
                            13.0,
                            IconKind::Edit,
                            pal.text_muted,
                            Color32::TRANSPARENT,
                            pal.hover_bg,
                            pal.selected_bg,
                            false,
                            6.0,
                            tr(&lang, "Sửa nhắc hẹn"),
                        )
                        .clicked()
                        {
                            let (date_str, time_str) = reminder_date_time_from_ts(rem.start_time);
                            state.modal = ModalKind::CreateBoardItem {
                                thread: thread.clone(),
                                is_reminder: true,
                                title: title.clone(),
                                hours_from_now: 0,
                                repeat: rem.repeat,
                                pin: is_pinned,
                                edit_topic_id: Some(rem.id.clone()),
                                date_str,
                                time_str,
                            };
                        }
                        if is_group
                            && icons::icon_button(
                                ui,
                                Vec2::splat(24.0),
                                13.0,
                                IconKind::Pin,
                                if is_pinned { pal.pin_amber } else { pal.text_muted },
                                Color32::TRANSPARENT,
                                pal.hover_bg,
                                pal.selected_bg,
                                false,
                                6.0,
                                if is_pinned {
                                    tr(&lang, "Bỏ ghim")
                                } else {
                                    tr(&lang, "Ghim lên bảng tin")
                                },
                            )
                            .clicked()
                        {
                            if let Some(p) = pinned_match.as_ref() {
                                runtime.send(UiCommand::UnpinTopic {
                                    thread: thread.clone(),
                                    topic_id: p.id.clone(),
                                    topic_type: p.topic_type,
                                });
                            } else {
                                runtime.send(UiCommand::PinBoardTopic {
                                    thread: thread.clone(),
                                    topic_id: rem.id.clone(),
                                    topic_type: if rem.topic_type != 0 {
                                        rem.topic_type
                                    } else {
                                        1
                                    },
                                });
                            }
                        }
                    });
                }
            });

            if jump_mid.is_some() || jump_cli_id.is_some() {
                ui.add_space(4.0);
                if ui
                    .add(
                        Button::new(
                            RichText::new(tr(&lang, "Xem trong chat"))
                                .size(theme::scaled_size(11.5))
                                .color(pal.accent_blue),
                        )
                        .fill(Color32::TRANSPARENT)
                        .frame(false),
                    )
                    .on_hover_cursor(CursorIcon::PointingHand)
                    .clicked()
                {
                    jump_to_thread_message(
                        state,
                        runtime,
                        thread,
                        jump_mid.as_deref(),
                        jump_cli_id,
                    );
                }
            }

            if is_group && !rem.id.is_empty() {
                let (self_accepted, self_rejected) = responses
                    .as_ref()
                    .map(|(accepts, rejects)| {
                        (
                            !state.self_uid.is_empty()
                                && accepts.iter().any(|u| u == &state.self_uid),
                            !state.self_uid.is_empty()
                                && rejects.iter().any(|u| u == &state.self_uid),
                        )
                    })
                    .unwrap_or((false, false));

                ui.add_space(6.0);
                ui.horizontal_wrapped(|ui| {
                    ui.spacing_mut().item_spacing = Vec2::new(6.0, 4.0);
                    let (join_label, join_icon, join_fill, join_fg, join_stroke) = if self_accepted {
                        (
                            tr(&lang, "Đã tham gia"),
                            Some(IconKind::Check),
                            pal.primary_btn_bg,
                            Color32::WHITE,
                            Stroke::NONE,
                        )
                    } else if self_rejected {
                        (
                            tr(&lang, "Tham gia"),
                            None,
                            pal.card_bg,
                            pal.text_primary,
                            Stroke::new(1.0, pal.border),
                        )
                    } else {
                        (
                            tr(&lang, "Tham gia"),
                            None,
                            pal.selected_bg,
                            pal.accent_blue,
                            Stroke::new(1.0, pal.accent_blue),
                        )
                    };
                    let join_resp = icon_label_button(
                        ui,
                        join_icon,
                        join_label,
                        theme::scaled_size(11.5),
                        join_fg,
                        join_fill,
                        join_stroke,
                        Vec2::new(72.0, 24.0),
                    );
                    join_resp.widget_info(|| {
                        egui::WidgetInfo::labeled(egui::Role::Button, true, join_label)
                    });
                    if join_resp.clicked() {
                        if !state.self_uid.is_empty() {
                            let entry = state.reminder_responses.entry(rem.id.clone()).or_default();
                            entry.1.retain(|u| u != &state.self_uid);
                            if !entry.0.contains(&state.self_uid) {
                                entry.0.push(state.self_uid.clone());
                            }
                        }
                        runtime.send(UiCommand::RespondReminder {
                            group_id: thread.thread_id.clone(),
                            event_id: rem.id.clone(),
                            response_type: 1,
                        });
                    }
                    let (reject_label, reject_icon, reject_fill, reject_fg, reject_stroke) =
                        if self_rejected {
                            (
                                tr(&lang, "Đã từ chối"),
                                Some(IconKind::Close),
                                pal.danger_red.gamma_multiply(0.14),
                                pal.danger_red,
                                Stroke::new(1.0, pal.danger_red),
                            )
                        } else {
                            (
                                tr(&lang, "Từ chối"),
                                None,
                                pal.card_bg,
                                pal.text_primary,
                                Stroke::new(1.0, pal.border),
                            )
                        };
                    let reject_resp = icon_label_button(
                        ui,
                        reject_icon,
                        reject_label,
                        theme::scaled_size(11.5),
                        reject_fg,
                        reject_fill,
                        reject_stroke,
                        Vec2::new(68.0, 24.0),
                    );
                    reject_resp.widget_info(|| {
                        egui::WidgetInfo::labeled(egui::Role::Button, true, reject_label)
                    });
                    if reject_resp.clicked() {
                        if !state.self_uid.is_empty() {
                            let entry = state.reminder_responses.entry(rem.id.clone()).or_default();
                            entry.0.retain(|u| u != &state.self_uid);
                            if !entry.1.contains(&state.self_uid) {
                                entry.1.push(state.self_uid.clone());
                            }
                        }
                        runtime.send(UiCommand::RespondReminder {
                            group_id: thread.thread_id.clone(),
                            event_id: rem.id.clone(),
                            response_type: 2,
                        });
                    }
                    let detail_label = tr(&lang, "Chi tiết");
                    let detail_resp = icon_label_button(
                        ui,
                        None,
                        detail_label,
                        theme::scaled_size(11.5),
                        pal.text_primary,
                        pal.card_bg,
                        Stroke::new(1.0, pal.border),
                        Vec2::new(56.0, 24.0),
                    );
                    detail_resp.widget_info(|| {
                        egui::WidgetInfo::labeled(egui::Role::Button, true, detail_label)
                    });
                    if detail_resp.clicked() {
                        runtime.send(UiCommand::GetReminderDetail {
                            thread: thread.clone(),
                            topic_id: rem.id.clone(),
                        });
                    }
                });
            }
        });
}

fn format_reminder_repeat(repeat: i32) -> Option<&'static str> {
    match repeat {
        1 => Some("Hàng ngày"),
        2 => Some("Hàng tuần"),
        3 => Some("Hàng tháng"),
        n if n > 0 => Some("Lặp lại"),
        _ => None,
    }
}

fn extract_reminder_participant_count(rem: &zalo_proto::models::ReminderItem) -> usize {
    let params_val = serde_json::from_str::<serde_json::Value>(&rem.params).ok();
    for src in [params_val.as_ref()] {
        let Some(v) = src else { continue };
        for key in ["numJoin", "joinCount", "acceptCount", "totalAccept"] {
            if let Some(n) = v.get(key).and_then(|x| x.as_u64())
                && n > 0
            {
                return n as usize;
            }
        }
        for key in ["joins", "accepts", "members", "participants"] {
            if let Some(arr) = v.get(key).and_then(|x| x.as_array())
                && !arr.is_empty()
            {
                return arr.len();
            }
        }
    }
    for key in ["numJoin", "joinCount", "acceptCount", "totalAccept"] {
        if let Some(n) = rem.extra.get(key).and_then(|x| x.as_u64())
            && n > 0
        {
            return n as usize;
        }
    }
    for key in ["joins", "accepts", "members", "participants"] {
        if let Some(arr) = rem.extra.get(key).and_then(|x| x.as_array())
            && !arr.is_empty()
        {
            return arr.len();
        }
    }
    0
}

fn draw_mute_quick_action(
    ui: &mut egui::Ui,
    runtime: &RuntimeHandle,
    lang: &str,
    pal: &ZaloPalette,
    thread: &ThreadKey,
    is_muted: bool,
) {
    let mute_label = if is_muted {
        tr(lang, "Bật thông báo")
    } else {
        tr(lang, "Tắt thông báo")
    };
    let resp = draw_quick_action(ui, pal, IconKind::BellOff, mute_label, is_muted);
    if is_muted {
        if resp.clicked() {
            runtime.send(UiCommand::SetMuted {
                thread: thread.clone(),
                muted: false,
                duration: MuteDuration::Forever,
            });
        }
    } else {
        Popup::menu(&resp).width(176.0).show(|ui| {
            for (label, duration) in [
                ("Trong 1 giờ", MuteDuration::OneHour),
                ("Trong 4 giờ", MuteDuration::FourHours),
                ("Cho đến 8:00 sáng", MuteDuration::Until8Am),
                ("Cho đến khi mở lại", MuteDuration::Forever),
            ] {
                if ui.button(tr(lang, label)).clicked() {
                    runtime.send(UiCommand::SetMuted {
                        thread: thread.clone(),
                        muted: true,
                        duration,
                    });
                    ui.close();
                }
            }
        });
    }
}

fn draw_pin_quick_action(
    ui: &mut egui::Ui,
    runtime: &RuntimeHandle,
    lang: &str,
    pal: &ZaloPalette,
    thread: &ThreadKey,
    is_pinned: bool,
) {
    let pin_label = if is_pinned {
        tr(lang, "Bỏ ghim")
    } else {
        tr(lang, "Ghim")
    };
    if draw_quick_action(ui, pal, IconKind::Pin, pin_label, is_pinned).clicked() {
        runtime.send(UiCommand::SetPinned {
            thread: thread.clone(),
            pinned: !is_pinned,
        });
    }
}

fn toggle_in_chat_search(state: &mut AppState) {
    state.in_chat_search_open = !state.in_chat_search_open;
    if !state.in_chat_search_open {
        state.in_chat_search_query.clear();
        state.in_chat_search_results.clear();
    }
}

fn draw_quick_action(
    ui: &mut egui::Ui,
    pal: &ZaloPalette,
    kind: IconKind,
    caption: &str,
    active: bool,
) -> egui::Response {
    let mut btn_resp = None;
    ui.vertical_centered(|ui| {
        let icon_color = if active {
            pal.accent_blue
        } else {
            pal.text_primary
        };
        let resp = icons::icon_button(
            ui,
            Vec2::splat(40.0),
            18.0,
            kind,
            icon_color,
            pal.input_bg,
            pal.hover_bg,
            pal.selected_bg,
            active,
            20.0,
            caption,
        );
        resp.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Button, true, caption));
        ui.add_space(5.0);
        ui.add(
            Label::new(
                RichText::new(caption)
                    .size(theme::scaled_size(11.5))
                    .color(if active {
                        pal.accent_blue
                    } else {
                        pal.text_secondary
                    }),
            )
            .selectable(false)
            .wrap(),
        );
        btn_resp = Some(resp);
    });
    btn_resp.expect("quick action icon button")
}

fn draw_group_section(
    ui: &mut egui::Ui,
    state: &mut AppState,
    runtime: &RuntimeHandle,
    pal: &ZaloPalette,
    thread: &ThreadKey,
) {
    let lang = state.settings.ui_language.clone();
    let Some(group) = state.groups.get(&thread.thread_id).cloned() else {
        return;
    };

    let member_total = group_member_count(&group);

    if draw_collapsible_header(
        ui,
        pal,
        &format!("{} ({member_total})", tr(&lang, "Thành viên nhóm")),
        state.drawer_members_expanded,
    )
    .clicked()
    {
        state.drawer_members_expanded = !state.drawer_members_expanded;
    }

    if !state.drawer_members_expanded {
        return;
    }

    Frame::new()
        .inner_margin(Margin::symmetric(H_PAD as i8, 8))
        .show(ui, |ui| {
            ui.set_width(ui.available_width());

            let (can_manage, can_rename, can_add) = group_permissions(state, &group.group_id);
            ui.horizontal(|ui| {
                let half_w = ((ui.available_width() - 8.0) * 0.5).max(100.0);
                let rename_lbl = tr(&lang, "Đổi tên nhóm");
                let rename_resp = theme::action_button(
                    ui,
                    can_rename,
                    Button::new(
                        RichText::new(rename_lbl)
                            .size(theme::scaled_size(12.5))
                            .color(if can_rename {
                                pal.text_primary
                            } else {
                                pal.text_muted
                            }),
                    )
                    .fill(pal.input_bg)
                    .stroke(Stroke::new(1.0, pal.border))
                    .corner_radius(CornerRadius::same(8))
                    .min_size(Vec2::new(half_w, 32.0)),
                );
                rename_resp.widget_info(|| {
                    egui::WidgetInfo::labeled(egui::Role::Button, can_rename, rename_lbl)
                });
                if rename_resp
                    .on_disabled_hover_text(tr(&lang, "Chỉ Trưởng/Phó nhóm mới được đổi tên nhóm"))
                    .clicked()
                {
                    state.modal = ModalKind::RenameGroup {
                        group_id: group.group_id.clone(),
                        name: group.name.clone(),
                    };
                }

                let add_lbl = tr(&lang, "Thêm thành viên");
                let add_resp = theme::action_button(
                    ui,
                    can_add,
                    Button::new(
                        RichText::new(add_lbl)
                            .size(theme::scaled_size(12.5))
                            .color(if can_add {
                                pal.text_primary
                            } else {
                                pal.text_muted
                            }),
                    )
                    .fill(pal.input_bg)
                    .stroke(Stroke::new(1.0, pal.border))
                    .corner_radius(CornerRadius::same(8))
                    .min_size(Vec2::new(half_w, 32.0)),
                );
                add_resp.widget_info(|| {
                    egui::WidgetInfo::labeled(egui::Role::Button, can_add, add_lbl)
                });
                if add_resp
                    .on_disabled_hover_text(tr(
                        &lang,
                        "Chỉ Trưởng/Phó nhóm mới được thêm thành viên",
                    ))
                    .clicked()
                {
                    state.modal = ModalKind::AddGroupMembers {
                        group_id: group.group_id.clone(),
                        search: String::new(),
                        selected_uids: HashSet::new(),
                    };
                }
            });

            ui.add_space(10.0);

            if can_manage && group.group_type < 2 {
                let confirm_id =
                    ui.make_persistent_id(("drawer_confirm_upgrade_community", &group.group_id));
                let mut confirm_open = ui
                    .ctx()
                    .data(|d| d.get_temp::<bool>(confirm_id).unwrap_or(false));
                let upg_lbl = tr(&lang, "Nâng cấp lên Cộng đồng");
                let upg_resp = ui
                    .add_sized(
                        Vec2::new(ui.available_width(), 32.0),
                        Button::new(
                            RichText::new(upg_lbl)
                                .size(theme::scaled_size(12.5))
                                .color(pal.accent_blue),
                        )
                        .fill(pal.input_bg)
                        .stroke(Stroke::new(1.0, pal.border))
                        .corner_radius(CornerRadius::same(8)),
                    )
                    .on_hover_cursor(CursorIcon::PointingHand);
                upg_resp.widget_info(|| {
                    egui::WidgetInfo::labeled(egui::Role::Button, true, upg_lbl)
                });
                if upg_resp.clicked() {
                    confirm_open = !confirm_open;
                    ui.ctx().data_mut(|d| d.insert_temp(confirm_id, confirm_open));
                    if confirm_open {
                        runtime.send(UiCommand::LoadCommunityQuota(Some(group.group_id.clone())));
                    }
                }
                if confirm_open {
                    ui.add_space(6.0);
                    let quota_info: Option<(i64, i64, i64, bool)> = state
                        .community_quota_by_group
                        .get(&group.group_id)
                        .map(|v| {
                            let quota = v
                                .get("quota")
                                .or_else(|| v.get("total"))
                                .and_then(|x| x.as_i64())
                                .unwrap_or(0);
                            let used = v.get("used").and_then(|x| x.as_i64()).unwrap_or(0);
                            let remaining = v
                                .get("remaining")
                                .and_then(|x| x.as_i64())
                                .unwrap_or_else(|| (quota - used).max(0));
                            let allowed = v
                                .get("allowed")
                                .or_else(|| v.get("canUpgrade"))
                                .and_then(|x| x.as_bool())
                                .unwrap_or(quota == 0 || remaining > 0);
                            (quota, used, remaining, allowed)
                        })
                        .or_else(|| {
                            state.community_quota.as_ref().map(|q| {
                                (
                                    q.quota as i64,
                                    q.used as i64,
                                    q.remaining as i64,
                                    q.allowed,
                                )
                            })
                        });
                    Frame::new()
                        .fill(pal.input_bg)
                        .corner_radius(CornerRadius::same(8))
                        .stroke(Stroke::new(1.0, pal.border))
                        .inner_margin(Margin::same(10))
                        .show(ui, |ui| {
                            ui.set_width(ui.available_width());
                            ui.label(
                                RichText::new(tr(
                                    &lang,
                                    "Xác nhận nâng cấp nhóm thành Cộng đồng để mở rộng quy mô thành viên.",
                                ))
                                .size(theme::scaled_size(12.0))
                                .color(pal.text_primary),
                            );
                            if let Some((quota, used, remaining, allowed)) = quota_info {
                                if quota > 0 {
                                    ui.add_space(4.0);
                                    ui.label(
                                        RichText::new(format!(
                                            "{} {used}/{quota} ({} {remaining})",
                                            tr(&lang, "Hạn mức cộng đồng: đã dùng"),
                                            tr(&lang, "còn lại")
                                        ))
                                        .size(theme::scaled_size(11.5))
                                        .color(pal.text_secondary),
                                    );
                                }
                                if !allowed {
                                    ui.label(
                                        RichText::new(tr(
                                            &lang,
                                            "Nhóm hoặc tài khoản hiện chưa đủ điều kiện nâng cấp.",
                                        ))
                                        .size(theme::scaled_size(11.5))
                                        .color(pal.pin_amber),
                                    );
                                }
                            }
                            ui.add_space(8.0);
                            let can_upgrade =
                                quota_info.is_none_or(|(quota, _, _, allowed)| allowed || quota == 0);
                            ui.horizontal(|ui| {
                                if theme::action_button(
                                    ui,
                                    can_upgrade,
                                    Button::new(theme::semibold(
                                        tr(&lang, "Xác nhận nâng cấp"),
                                        12.0,
                                        Color32::WHITE,
                                    ))
                                    .fill(pal.primary_btn_bg)
                                    .corner_radius(CornerRadius::same(6)),
                                )
                                .clicked()
                                {
                                    runtime.send(UiCommand::UpgradeGroupToCommunity(
                                        group.group_id.clone(),
                                    ));
                                    ui.ctx().data_mut(|d| d.insert_temp(confirm_id, false));
                                }
                                if ui
                                    .add(
                                        Button::new(
                                            RichText::new(tr(&lang, "Hủy"))
                                                .size(theme::scaled_size(12.0))
                                                .color(pal.text_secondary),
                                        )
                                        .fill(pal.card_bg)
                                        .stroke(Stroke::new(1.0, pal.border))
                                        .corner_radius(CornerRadius::same(6)),
                                    )
                                    .on_hover_cursor(CursorIcon::PointingHand)
                                    .clicked()
                                {
                                    ui.ctx().data_mut(|d| d.insert_temp(confirm_id, false));
                                }
                            });
                        });
                }
                ui.add_space(10.0);
            }

            let lock_view_member =
                group_setting_parsed(&group).is_some_and(|s| s.lock_view_member != 0);
            if lock_view_member && !can_manage {
                Frame::new()
                    .fill(pal.input_bg)
                    .corner_radius(CornerRadius::same(8))
                    .inner_margin(Margin::symmetric(10, 10))
                    .stroke(Stroke::new(1.0, pal.border))
                    .show(ui, |ui| {
                        ui.set_width(ui.available_width());
                        ui.horizontal(|ui| {
                            ui.spacing_mut().item_spacing.x = 8.0;
                            let (ic_r, _) =
                                ui.allocate_exact_size(Vec2::splat(18.0), Sense::hover());
                            icons::paint_icon(
                                ui.painter(),
                                ic_r.center(),
                                15.0,
                                IconKind::Lock,
                                pal.text_muted,
                            );
                            ui.add(
                                Label::new(
                                    RichText::new(tr(
                                        &lang,
                                        "Danh sách thành viên đã bị ẩn bởi quản trị nhóm",
                                    ))
                                    .size(theme::scaled_size(12.5))
                                    .color(pal.text_muted),
                                )
                                .selectable(false)
                                .wrap(),
                            );
                        });
                    });
                return;
            }

            let mut seen_uids = HashSet::new();
            let mut members: Vec<(String, String, String, bool)> = Vec::new();
            for m in &group.members {
                if !seen_uids.insert(m.uid.clone()) {
                    continue;
                }
                let name = state.user_display_label(&m.uid, &m.display_name);
                let user_entry = state.users.get(&m.uid);
                let avt = if let Some(u) = user_entry
                    && !u.avatar.trim().is_empty()
                {
                    u.avatar.clone()
                } else if !m.avatar.trim().is_empty() {
                    m.avatar.clone()
                } else {
                    state.resolve_avatar_url(&m.uid).unwrap_or("").to_string()
                };
                let is_admin =
                    m.is_admin || group.creator_id == m.uid || group.admin_ids.contains(&m.uid);
                members.push((m.uid.clone(), name, avt, is_admin));
            }
            for uid in &group.member_ids {
                if !seen_uids.insert(uid.clone()) {
                    continue;
                }
                let name = state.user_display_label(uid, "");
                let user_entry = state.users.get(uid);
                let avt = if let Some(u) = user_entry
                    && !u.avatar.trim().is_empty()
                {
                    u.avatar.clone()
                } else {
                    state.resolve_avatar_url(uid).unwrap_or("").to_string()
                };
                let is_admin = group.creator_id == *uid || group.admin_ids.contains(uid);
                members.push((uid.clone(), name, avt, is_admin));
            }

            let creator_id = group.creator_id.as_str();
            let self_uid = state.self_uid.as_str();
            members.sort_by_cached_key(|(uid, name, _, is_admin)| {
                let rank: u8 = if uid == creator_id {
                    0
                } else if *is_admin {
                    1
                } else if uid == self_uid {
                    2
                } else {
                    3
                };
                (rank, fold_vietnamese(name))
            });

            let search_id = ui.make_persistent_id(("drawer_group_member_search", &group.group_id));
            let mut member_search = ui
                .ctx()
                .data(|d| d.get_temp::<String>(search_id).unwrap_or_default());
            Frame::new()
                .fill(pal.input_bg)
                .corner_radius(CornerRadius::same(14))
                .stroke(Stroke::new(1.0, pal.border))
                .inner_margin(Margin::symmetric(8, 3))
                .show(ui, |ui| {
                    ui.set_width(ui.available_width());
                    ui.horizontal(|ui| {
                        let (ic_r, _) = ui.allocate_exact_size(Vec2::splat(14.0), Sense::hover());
                        icons::paint_icon(
                            ui.painter(),
                            ic_r.center(),
                            13.0,
                            IconKind::Search,
                            pal.text_muted,
                        );
                        let reserve = if member_search.is_empty() { 0.0 } else { 26.0 };
                        let edit_w = (ui.available_width() - reserve).max(60.0);
                        ui.add_sized(
                            Vec2::new(edit_w, 24.0),
                            egui::TextEdit::singleline(&mut member_search)
                                .frame(Frame::NONE)
                                .hint_text(tr(&lang, "Tìm thành viên...")),
                        );
                        if !member_search.is_empty()
                            && icons::icon_button(
                                ui,
                                Vec2::splat(24.0),
                                11.0,
                                IconKind::Close,
                                pal.text_muted,
                                Color32::TRANSPARENT,
                                pal.hover_bg,
                                pal.selected_bg,
                                false,
                                12.0,
                                tr(&lang, "Xóa tìm kiếm"),
                            )
                            .clicked()
                        {
                            member_search.clear();
                        }
                    });
                });
            ui.ctx()
                .data_mut(|d| d.insert_temp(search_id, member_search.clone()));
            ui.add_space(6.0);

            let loaded_members_count = members.len();
            let q_folded = fold_vietnamese(member_search.trim());
            if !q_folded.is_empty() {
                members.retain(|(uid, name, _, _)| {
                    fold_vietnamese(name).contains(&q_folded)
                        || state.users.get(uid).is_some_and(|u| {
                            fold_vietnamese(&u.alias).contains(&q_folded)
                                || fold_vietnamese(&u.display_name).contains(&q_folded)
                                || fold_vietnamese(&u.zalo_name).contains(&q_folded)
                        })
                });
            }

            if members.is_empty() {
                draw_empty_media_label(ui, pal, tr(&lang, "Không tìm thấy thành viên phù hợp"));
            } else {
                let now_ms = Utc::now().timestamp_millis();
                let row_h = (44.0 * theme::current_font_scale().max(1.0)).round();
                let text_h = (row_h - 8.0).max(34.0);
                ScrollArea::vertical()
                    .id_salt("drawer_group_members")
                    .max_height(220.0)
                    .auto_shrink([false, true])
                    .show(ui, |ui| {
                        for (uid, name, avt, is_admin) in &members {
                        ui.push_id(uid, |ui| {
                            let presence = state.resolve_user_presence(uid, now_ms);
                            let online = matches!(presence, UserPresenceStatus::Online { .. });
                            let avail_w = ui.available_width();
                            let popup_id = ui.make_persistent_id(("member_menu", &group.group_id, uid));
                            let popup_open = Popup::is_id_open(ui.ctx(), popup_id);
                            let (row_rect, row_resp) =
                                ui.allocate_exact_size(Vec2::new(avail_w, row_h), Sense::click());

                            if ui.is_rect_visible(row_rect) {
                                let hovered = row_resp.hovered()
                                    || row_resp.context_menu_opened()
                                    || popup_open;
                                if hovered {
                                    ui.painter().rect_filled(
                                        row_rect,
                                        CornerRadius::same(6),
                                        pal.hover_bg,
                                    );
                                }
                                let inner = row_rect.shrink2(Vec2::new(6.0, 4.0));
                                let mut row_ui = ui.new_child(
                                    UiBuilder::new()
                                        .max_rect(inner)
                                        .layout(Layout::left_to_right(Align::Center)),
                                );

                                avatar::draw_avatar_on(
                                    &mut row_ui,
                                    state,
                                    runtime,
                                    pal,
                                    avt,
                                    name,
                                    32.0,
                                    online,
                                    false,
                                    if hovered { pal.hover_bg } else { pal.sidebar_bg },
                                );
                                row_ui.add_space(6.0);

                                let role_seg: Option<(&str, Color32)> = if *uid == group.creator_id {
                                    Some((tr(&lang, "Trưởng nhóm"), pal.pin_amber))
                                } else if *is_admin || group.admin_ids.contains(uid) {
                                    Some((tr(&lang, "Phó nhóm"), pal.accent_blue))
                                } else {
                                    None
                                };
                                let presence_seg: Option<(String, Color32)> = match &presence {
                                    UserPresenceStatus::Online { .. } => {
                                        Some((tr(&lang, "Đang hoạt động").to_string(), pal.online_text))
                                    }
                                    UserPresenceStatus::LastActive(ts) => {
                                        let txt = format_last_online_i18n(*ts, &lang);
                                        (!txt.is_empty()).then_some((txt, pal.text_muted))
                                    }
                                    UserPresenceStatus::Hidden | UserPresenceStatus::Unknown => None,
                                };
                                let relation_seg: Option<(String, Color32)> = if uid != &state.self_uid {
                                    state
                                        .collect_user_status_badges(uid, false, false, &lang)
                                        .into_iter()
                                        .find(|b| {
                                            b.label == tr(&lang, "Đã chặn")
                                                || b.label == tr(&lang, "Người lạ")
                                                || b.label == tr(&lang, "Bạn thân")
                                                || b.label == tr(&lang, "Doanh nghiệp")
                                        })
                                        .map(|b| (b.label, status_badge_tone_color(pal, b.tone)))
                                } else {
                                    None
                                };

                                row_ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                                    if hovered {
                                        let (more_r, _) =
                                            ui.allocate_exact_size(Vec2::splat(20.0), Sense::hover());
                                        icons::paint_icon(
                                            ui.painter(),
                                            more_r.center(),
                                            14.0,
                                            IconKind::MoreVertical,
                                            pal.text_secondary,
                                        );
                                    }

                                    let rem_w = ui.available_width().max(60.0);
                                    ui.allocate_ui_with_layout(
                                        Vec2::new(rem_w, text_h),
                                        Layout::top_down(Align::LEFT),
                                        |ui| {
                                            ui.spacing_mut().item_spacing.y = 0.0;
                                            let shown_name = if *uid == state.self_uid {
                                                format!("{name} ({})", tr(&lang, "Bạn"))
                                            } else {
                                                name.clone()
                                            };
                                            ui.add(
                                                Label::new(
                                                    RichText::new(shown_name)
                                                        .size(theme::scaled_size(13.0))
                                                        .color(pal.text_primary),
                                                )
                                                .selectable(false)
                                                .truncate(),
                                            );
                                            let mut segs: Vec<(String, Color32)> = Vec::new();
                                            if let Some((r_lbl, r_col)) = role_seg {
                                                segs.push((r_lbl.to_string(), r_col));
                                            }
                                            if let Some(p) = presence_seg {
                                                segs.push(p);
                                            }
                                            if let Some(rel) = relation_seg {
                                                segs.push(rel);
                                            }
                                            if !segs.is_empty() {
                                                let last_idx = segs.len() - 1;
                                                ui.horizontal(|ui| {
                                                    ui.spacing_mut().item_spacing.x = 0.0;
                                                    for (idx, (txt, col)) in segs.into_iter().enumerate() {
                                                        if idx > 0 {
                                                            ui.add(
                                                                Label::new(
                                                                    RichText::new(" • ")
                                                                        .size(theme::scaled_size(11.0))
                                                                        .color(pal.text_muted),
                                                                )
                                                                .selectable(false),
                                                            );
                                                        }
                                                        let lbl = Label::new(
                                                            RichText::new(txt)
                                                                .size(theme::scaled_size(11.0))
                                                                .color(col),
                                                        )
                                                        .selectable(false);
                                                        if idx == last_idx {
                                                            ui.add(lbl.truncate());
                                                        } else {
                                                            ui.add(lbl);
                                                        }
                                                    }
                                                });
                                            }
                                        },
                                    );
                                });
                            }

                            let target_is_admin = *is_admin || group.admin_ids.contains(uid);
                            let row_resp = row_resp.on_hover_cursor(CursorIcon::PointingHand);
                            Popup::menu(&row_resp).id(popup_id).width(196.0).show(|ui| {
                                draw_member_menu(
                                    ui,
                                    state,
                                    runtime,
                                    pal,
                                    &group.group_id,
                                    &group.creator_id,
                                    uid,
                                    name,
                                    target_is_admin,
                                    can_manage,
                                );
                            });
                            row_resp.context_menu(|ui| {
                                draw_member_menu(
                                    ui,
                                    state,
                                    runtime,
                                    pal,
                                    &group.group_id,
                                    &group.creator_id,
                                    uid,
                                    name,
                                    target_is_admin,
                                    can_manage,
                                );
                            });
                        });
                    }
                });
                let page_id = drawer_group_members_page_id(&group.group_id);
                let now_ms = Utc::now().timestamp_millis();
                let mut pg = ui.ctx().data(|d| {
                    d.get_temp::<DrawerGroupMembersPageState>(page_id)
                        .unwrap_or_else(DrawerGroupMembersPageState::reset)
                });
                pg.page = pg.page.max(1);
                if pg.last_loaded_count > 0 && loaded_members_count < pg.last_loaded_count {
                    pg = DrawerGroupMembersPageState::reset();
                    pg.last_loaded_count = loaded_members_count;
                } else if loaded_members_count > pg.last_loaded_count {
                    pg.pending = false;
                    pg.last_loaded_count = loaded_members_count;
                } else if pg.pending
                    && (state.toast.as_ref().is_some_and(|t| {
                        t.is_error && t.text.contains("Không tải được danh sách thành viên")
                    }) || now_ms.saturating_sub(pg.req_ms) > 15_000)
                {
                    pg.page = (pg.page - 1).max(1);
                    pg.pending = false;
                }
                ui.ctx().data_mut(|d| d.insert_temp(page_id, pg.clone()));

                if (loaded_members_count as i32) < group.total_member {
                    let cur_page = pg.page;
                    ui.add_space(6.0);
                    let load_more_lbl = format!(
                        "{} ({}/{})",
                        tr(&lang, "Tải thêm thành viên"),
                        loaded_members_count,
                        group.total_member
                    );
                    let load_more_resp = ui
                        .add_sized(
                            Vec2::new(ui.available_width(), 30.0),
                            Button::new(
                                RichText::new(&load_more_lbl)
                                    .size(theme::scaled_size(12.0))
                                    .color(pal.accent_blue),
                            )
                            .fill(pal.input_bg)
                            .stroke(Stroke::new(1.0, pal.border))
                            .corner_radius(CornerRadius::same(8)),
                        )
                        .on_hover_cursor(CursorIcon::PointingHand);
                    load_more_resp.widget_info(|| {
                        egui::WidgetInfo::labeled(egui::Role::Button, true, &load_more_lbl)
                    });
                    if load_more_resp.clicked() && !pg.pending {
                        let next_page = cur_page + 1;
                        let next_state = DrawerGroupMembersPageState {
                            page: next_page,
                            last_loaded_count: loaded_members_count,
                            pending: true,
                            req_ms: now_ms,
                        };
                        ui.ctx().data_mut(|d| d.insert_temp(page_id, next_state));
                        runtime.send(UiCommand::LoadGroupMembersPage {
                            group_id: group.group_id.clone(),
                            page: next_page,
                        });
                    }
                }
            }
        });
}

#[allow(clippy::too_many_arguments)]
fn draw_member_menu(
    ui: &mut egui::Ui,
    state: &mut AppState,
    runtime: &RuntimeHandle,
    pal: &ZaloPalette,
    group_id: &str,
    creator_id: &str,
    uid: &str,
    name: &str,
    is_admin: bool,
    can_manage: bool,
) {
    let lang = state.settings.ui_language.clone();
    if ui.button(tr(&lang, "Xem hồ sơ")).clicked() {
        state.modal = ModalKind::UserProfile(uid.to_string());
        ui.close();
    }
    if uid != state.self_uid && ui.button(tr(&lang, "Nhắn tin")).clicked() {
        let key = ThreadKey::user(uid);
        if !is_locked_hidden_thread(state, &key) {
            state.nav_tab = NavTab::Messages;
            state.selected_thread = Some(key.clone());
            state.in_chat_search_open = false;
            state.in_chat_search_query.clear();
            state.in_chat_search_results.clear();
            runtime.send(UiCommand::SelectConversation(key));
        }
        ui.close();
    }
    if uid != state.self_uid && !state.users.get(uid).is_some_and(|u| u.is_friend) {
        let sent_id = egui::Id::unique("optimistic_sent_friend_reqs");
        let already_sent = state.sent_requests.iter().any(|r| r.user_id == uid)
            || ui
                .ctx()
                .data(|d| d.get_temp::<HashSet<String>>(sent_id).unwrap_or_default())
                .contains(uid);
        if theme::action_button(
            ui,
            !already_sent,
            Button::new(if already_sent {
                tr(&lang, "Đã gửi lời mời kết bạn")
            } else {
                tr(&lang, "Kết bạn")
            }),
        )
        .clicked()
            && !already_sent
        {
            ui.ctx().data_mut(|d| {
                let mut set = d.get_temp::<HashSet<String>>(sent_id).unwrap_or_default();
                set.insert(uid.to_string());
                d.insert_temp(sent_id, set);
            });
            runtime.send(UiCommand::SendFriendRequest {
                user_id: uid.to_string(),
                message: String::new(),
            });
            ui.close();
        }
    }
    if can_manage && uid != state.self_uid && uid != creator_id {
        let is_owner = !state.self_uid.is_empty() && state.self_uid == creator_id;
        ui.separator();
        if is_owner {
            if is_admin {
                if ui.button(tr(&lang, "Hủy Phó nhóm")).clicked() {
                    runtime.send(UiCommand::RemoveGroupAdmin {
                        group_id: group_id.to_string(),
                        member_id: uid.to_string(),
                    });
                    ui.close();
                }
            } else if ui.button(tr(&lang, "Chỉ định Phó nhóm")).clicked() {
                runtime.send(UiCommand::AddGroupAdmin {
                    group_id: group_id.to_string(),
                    member_id: uid.to_string(),
                });
                ui.close();
            }
            if ui.button(tr(&lang, "Chuyển quyền Trưởng nhóm")).clicked() {
                state.modal = ModalKind::Confirm(ConfirmAction::TransferOwner {
                    group_id: group_id.to_string(),
                    new_owner_id: uid.to_string(),
                    new_owner_name: name.to_string(),
                });
                ui.close();
            }
        }
        if (is_owner || !is_admin)
            && ui
                .button(RichText::new(tr(&lang, "Chặn khỏi nhóm")).color(pal.danger_red))
                .clicked()
        {
            request_block_group_member_confirm(ui.ctx(), group_id, uid, name);
            ui.close();
        }
        if (is_owner || !is_admin)
            && ui
                .button(RichText::new(tr(&lang, "Xóa khỏi nhóm")).color(pal.danger_red))
                .clicked()
        {
            state.modal = ModalKind::Confirm(ConfirmAction::KickMember {
                group_id: group_id.to_string(),
                member_id: uid.to_string(),
                member_name: name.to_string(),
            });
            ui.close();
        }
    }
}

fn draw_group_link_section(
    ui: &mut egui::Ui,
    state: &mut AppState,
    runtime: &RuntimeHandle,
    pal: &ZaloPalette,
    thread: &ThreadKey,
) {
    let now_ms = Utc::now().timestamp_millis();
    let req_id = ui.make_persistent_id(("group_link_fetch_ts", &thread.thread_id));
    if !state.group_links.contains_key(&thread.thread_id) {
        let last_req = ui.ctx().data(|d| d.get_temp::<i64>(req_id).unwrap_or(0));
        if now_ms - last_req > 30_000 {
            ui.ctx().data_mut(|d| d.insert_temp(req_id, now_ms));
            runtime.send(UiCommand::FetchGroupLink(thread.thread_id.clone()));
        }
    }

    let is_admin = state.groups.get(&thread.thread_id).is_some_and(|g| {
        !state.self_uid.is_empty()
            && (g.creator_id == state.self_uid || g.admin_ids.contains(&state.self_uid))
    });

    let lang = state.settings.ui_language.clone();
    Frame::new()
        .inner_margin(Margin::symmetric(H_PAD as i8, 10))
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.label(theme::semibold(
                tr(&lang, "Link tham gia nhóm"),
                14.0,
                pal.text_primary,
            ));
            ui.add_space(6.0);

            if let Some(detail) = state.group_links.get(&thread.thread_id).cloned() {
                let has_link = detail.enabled && !detail.link.trim().is_empty();
                let link_display = if has_link {
                    detail.link.as_str()
                } else {
                    tr(&lang, "Link tham gia nhóm đang tắt")
                };

                Frame::new()
                    .fill(pal.input_bg)
                    .corner_radius(CornerRadius::same(8))
                    .inner_margin(Margin::symmetric(10, 7))
                    .stroke(Stroke::new(1.0, pal.border))
                    .show(ui, |ui| {
                        ui.set_width(ui.available_width());
                        ui.add(
                            Label::new(
                                RichText::new(link_display).size(theme::scaled_size(12.5)).color(if has_link {
                                    pal.accent_blue
                                } else {
                                    pal.text_muted
                                }),
                            )
                            .selectable(has_link)
                            .truncate(),
                        );
                    });

                ui.add_space(6.0);
                ui.horizontal_wrapped(|ui| {
                    ui.spacing_mut().item_spacing = egui::vec2(6.0, 6.0);
                    let half_w = ((ui.available_width() - 6.0) * 0.5).max(96.0);
                    let copy_lbl = tr(&lang, "Sao chép link");
                    let copy_resp = theme::action_button(
                        ui,
                        has_link,
                        Button::new(
                            RichText::new(copy_lbl)
                                .size(theme::scaled_size(12.5))
                                .color(if has_link {
                                    pal.text_primary
                                } else {
                                    pal.text_muted
                                }),
                        )
                        .fill(pal.input_bg)
                        .stroke(Stroke::new(1.0, pal.border))
                        .corner_radius(CornerRadius::same(8))
                        .min_size(Vec2::new(half_w, 30.0)),
                    );
                    copy_resp.widget_info(|| {
                        egui::WidgetInfo::labeled(egui::Role::Button, has_link, copy_lbl)
                    });
                    if copy_resp.clicked() {
                        copy_text_to_clipboard(
                            state,
                            &detail.link,
                            tr(&lang, "Đã sao chép link tham gia nhóm."),
                            tr(&lang, "Không sao chép được liên kết"),
                        );
                    }

                    let qr_lbl = tr(&lang, "Xem mã QR");
                    let qr_resp = theme::action_button(
                        ui,
                        has_link,
                        Button::new(
                            RichText::new(qr_lbl)
                                .size(theme::scaled_size(12.5))
                                .color(if has_link {
                                    pal.text_primary
                                } else {
                                    pal.text_muted
                                }),
                        )
                        .fill(pal.input_bg)
                        .stroke(Stroke::new(1.0, pal.border))
                        .corner_radius(CornerRadius::same(8))
                        .min_size(Vec2::new(half_w, 30.0)),
                    );
                    qr_resp.widget_info(|| {
                        egui::WidgetInfo::labeled(egui::Role::Button, has_link, qr_lbl)
                    });
                    if qr_resp.clicked() {
                        open_group_management(
                            state,
                            runtime,
                            &thread.thread_id,
                            GroupMgmtTab::Settings,
                        );
                    }

                    if is_admin {
                        let renew_label = if has_link {
                            tr(&lang, "Làm mới link")
                        } else {
                            tr(&lang, "Bật link tham gia")
                        };
                        let renew_resp = ui
                            .add(
                                Button::new(
                                    RichText::new(renew_label)
                                        .size(theme::scaled_size(12.5))
                                        .color(pal.text_primary),
                                )
                                .fill(pal.input_bg)
                                .stroke(Stroke::new(1.0, pal.border))
                                .corner_radius(CornerRadius::same(8))
                                .min_size(Vec2::new(half_w, 30.0)),
                            )
                            .on_hover_cursor(CursorIcon::PointingHand);
                        renew_resp.widget_info(|| {
                            egui::WidgetInfo::labeled(egui::Role::Button, true, renew_label)
                        });
                        if renew_resp.clicked() {
                            runtime.send(UiCommand::RenewGroupLink(thread.thread_id.clone()));
                        }

                        if has_link {
                            let disable_lbl = tr(&lang, "Tắt link");
                            let disable_resp = ui
                                .add(
                                    Button::new(
                                        RichText::new(disable_lbl)
                                            .size(theme::scaled_size(12.5))
                                            .color(pal.danger_red),
                                    )
                                    .fill(pal.input_bg)
                                    .stroke(Stroke::new(1.0, pal.border))
                                    .corner_radius(CornerRadius::same(8))
                                    .min_size(Vec2::new(half_w, 30.0)),
                                )
                                .on_hover_cursor(CursorIcon::PointingHand);
                            disable_resp.widget_info(|| {
                                egui::WidgetInfo::labeled(egui::Role::Button, true, disable_lbl)
                            });
                            if disable_resp.clicked() {
                                runtime.send(UiCommand::DisableGroupLink(thread.thread_id.clone()));
                            }
                        }
                    }
                });
            } else {
                ui.horizontal(|ui| {
                    ui.spinner();
                    ui.label(
                        RichText::new(tr(&lang, "Đang tải link tham gia nhóm..."))
                            .size(theme::scaled_size(12.5))
                            .color(pal.text_muted),
                    );
                });
            }
        });
}

fn draw_shared_media_section(
    ui: &mut egui::Ui,
    state: &mut AppState,
    runtime: &RuntimeHandle,
    pal: &ZaloPalette,
    thread: &ThreadKey,
    is_cloud: bool,
) {
    let lang = state.settings.ui_language.clone();
    if draw_collapsible_header(
        ui,
        pal,
        tr(&lang, "Kho lưu trữ"),
        state.drawer_media_expanded,
    )
    .clicked()
    {
        state.drawer_media_expanded = !state.drawer_media_expanded;
    }

    if !state.drawer_media_expanded {
        return;
    }

    let shared_arc = collect_thread_shared_items_cached(ui.ctx(), state, thread);
    let voice_arc = collect_thread_voice_items_cached(ui.ctx(), state, thread);
    let tmap_key = AppState::thread_map_key(&thread.thread_id, thread.thread_type);
    let can_delete_store = is_cloud || thread.thread_type == ThreadType::Group;

    Frame::new()
        .inner_margin(Margin::symmetric(H_PAD as i8, 8))
        .show(ui, |ui| {
            ui.set_width(ui.available_width());

            draw_media_tabs(ui, state, runtime, pal, thread);
            ui.add_space(8.0);
            draw_media_filter_bar(ui, state, pal, thread, "drawer_media");
            ui.add_space(8.0);

            let extra_filters = read_media_extra_filters(ui.ctx(), "drawer_media", &thread.thread_id);
            match state.right_drawer_tab {
                RightDrawerMediaTab::Images => {
                    let mut filtered = filter_shared_media(state, &shared_arc.0);
                    filtered.retain(|it| extra_filters.matches_ts(it.ts));
                    draw_images_grid(
                        ui,
                        state,
                        runtime,
                        pal,
                        thread,
                        &filtered,
                        can_delete_store,
                    );
                }
                RightDrawerMediaTab::Files => {
                    let mut filtered = filter_shared_files(state, &shared_arc.1);
                    filtered.retain(|it| {
                        let ext = infer_file_ext(&it.name, &it.url, &it.file_ext);
                        extra_filters.matches_ts(it.ts) && extra_filters.matches_file_ext(&ext)
                    });
                    draw_files_list(ui, state, runtime, pal, thread, filtered, can_delete_store);
                }
                RightDrawerMediaTab::Links => {
                    let mut filtered = filter_shared_links(state, &shared_arc.2);
                    filtered.retain(|it| extra_filters.matches_ts(it.ts));
                    draw_links_list(ui, state, runtime, pal, thread, filtered, can_delete_store);
                }
                RightDrawerMediaTab::Voice => {
                    let mut filtered = filter_voice_items(state, &voice_arc);
                    filtered.retain(|m| extra_filters.matches_ts(m.ts));
                    draw_voice_list(ui, state, runtime, pal, thread, &filtered, 15);
                }
            }

            if thread.thread_type == ThreadType::User
                && !is_cloud
                && state.thread_has_more.get(&tmap_key).copied().unwrap_or(true)
            {
                ui.add_space(6.0);
                let loading_older =
                    state.loading_history_thread.as_deref() == Some(tmap_key.as_str());
                let older_label = if loading_older {
                    tr(&lang, "Đang tải tin nhắn cũ...")
                } else {
                    tr(&lang, "Tải thêm tin nhắn cũ")
                };
                let older_resp = theme::action_button(
                    ui,
                    !loading_older,
                    Button::new(
                        RichText::new(older_label)
                            .size(theme::scaled_size(12.0))
                            .color(pal.accent_blue),
                    )
                    .fill(pal.input_bg)
                    .stroke(Stroke::new(1.0, pal.border))
                    .corner_radius(CornerRadius::same(8))
                    .min_size(Vec2::new(ui.available_width(), 30.0)),
                );
                older_resp.widget_info(|| {
                    egui::WidgetInfo::labeled(egui::Role::Button, !loading_older, older_label)
                });
                if older_resp.clicked()
                {
                    state.loading_history_thread = Some(tmap_key);
                    runtime.send(UiCommand::LoadOlderMessages(thread.clone()));
                }
            }

            ui.add_space(6.0);
            let view_all_lbl = tr(&lang, "Xem tất cả");
            let view_all_resp = ui
                .add_sized(
                    Vec2::new(ui.available_width(), 32.0),
                    Button::new(
                        RichText::new(view_all_lbl)
                            .size(theme::scaled_size(12.5))
                            .color(pal.text_primary),
                    )
                    .fill(pal.input_bg)
                    .stroke(Stroke::new(1.0, pal.border))
                    .corner_radius(CornerRadius::same(8)),
                )
                .on_hover_cursor(CursorIcon::PointingHand);
            view_all_resp.widget_info(|| {
                egui::WidgetInfo::labeled(egui::Role::Button, true, view_all_lbl)
            });
            if view_all_resp.clicked()
            {
                state.modal = ModalKind::MediaGallery {
                    thread: thread.clone(),
                    filter: state.right_drawer_tab,
                };
            }
        });
}

pub(crate) fn find_thread_message_by_id(
    state: &AppState,
    thread: &ThreadKey,
    msg_id: &str,
) -> Option<DbMessage> {
    let target = msg_id.trim();
    if target.is_empty() {
        return None;
    }
    let tmap_key = AppState::thread_map_key(&thread.thread_id, thread.thread_type);
    state
        .messages_by_thread
        .get(&tmap_key)
        .and_then(|list| {
            list.iter()
                .find(|m| m.msg_id == target || m.cli_msg_id == target)
                .cloned()
        })
        .or_else(|| {
            state.voice_items_by_thread.get(&tmap_key).and_then(|list| {
                list.iter()
                    .find(|m| m.msg_id == target || m.cli_msg_id == target)
                    .cloned()
            })
        })
}

fn message_slice_fingerprint(msgs: &[DbMessage], h: &mut DefaultHasher) {
    msgs.len().hash(h);
    for m in msgs {
        m.id.hash(h);
        m.msg_id.hash(h);
        m.ts.hash(h);
        m.is_deleted.hash(h);
        m.is_recalled.hash(h);
        m.content_json.len().hash(h);
    }
}

fn build_thread_voice_items<F>(
    voice_list: &[DbMessage],
    thread_msgs: &[DbMessage],
    mut parse_att: F,
) -> Vec<DbMessage>
where
    F: FnMut(usize, &DbMessage) -> ParsedMessageAttachment,
{
    let mut items = Vec::new();
    let mut seen_keys = HashSet::new();
    let mut push_if_voice = |idx: usize, msg: &DbMessage| {
        if msg.is_deleted || msg.is_recalled {
            return;
        }
        let att = parse_att(idx, msg);
        if att.kind != AttachmentRenderKind::Voice || att.url.trim().is_empty() {
            return;
        }
        let dedup = if !msg.msg_id.is_empty() {
            format!("m:{}", msg.msg_id)
        } else if !msg.cli_msg_id.is_empty() {
            format!("c:{}", msg.cli_msg_id)
        } else {
            format!("u:{}", att.url)
        };
        if seen_keys.insert(dedup) {
            items.push(msg.clone());
        }
    };
    for (idx, msg) in voice_list.iter().enumerate() {
        push_if_voice(idx, msg);
    }
    let offset = voice_list.len();
    for (idx, msg) in thread_msgs.iter().enumerate() {
        push_if_voice(offset + idx, msg);
    }
    items.sort_by_key(|m| std::cmp::Reverse(m.ts));
    items
}

pub(crate) fn collect_thread_voice_items_cached(
    ctx: &egui::Context,
    state: &mut AppState,
    thread: &ThreadKey,
) -> Arc<Vec<DbMessage>> {
    let tmap_key = AppState::thread_map_key(&thread.thread_id, thread.thread_type);
    let fp = {
        let mut h = DefaultHasher::new();
        let voice_list = state
            .voice_items_by_thread
            .get(&tmap_key)
            .map(Vec::as_slice)
            .unwrap_or(&[]);
        let thread_msgs = state
            .messages_by_thread
            .get(&tmap_key)
            .map(Vec::as_slice)
            .unwrap_or(&[]);
        message_slice_fingerprint(voice_list, &mut h);
        message_slice_fingerprint(thread_msgs, &mut h);
        h.finish()
    };
    let cache_id = egui::Id::unique("voice_items_cache");
    if let Some((cached_key, cached_fp, cached_arc)) =
        ctx.data(|d| d.get_temp::<(String, u64, Arc<Vec<DbMessage>>)>(cache_id))
        && cached_key == tmap_key
        && cached_fp == fp
    {
        return cached_arc;
    }

    let voice_list = state
        .voice_items_by_thread
        .get(&tmap_key)
        .cloned()
        .unwrap_or_default();
    let thread_msgs = state
        .messages_by_thread
        .get(&tmap_key)
        .cloned()
        .unwrap_or_default();
    let parsed: Vec<Arc<ParsedMessageAttachment>> = voice_list
        .iter()
        .chain(thread_msgs.iter())
        .map(|m| state.cached_parsed_attachment(m))
        .collect();
    let res = Arc::new(build_thread_voice_items(&voice_list, &thread_msgs, |idx, _| {
        (*parsed[idx]).clone()
    }));
    ctx.data_mut(|d| d.insert_temp(cache_id, (tmap_key, fp, Arc::clone(&res))));
    res
}

pub(crate) fn collect_thread_media_senders(
    state: &AppState,
    thread: &ThreadKey,
) -> Vec<(String, String)> {
    let tmap_key = AppState::thread_map_key(&thread.thread_id, thread.thread_type);
    let mut map: HashMap<String, String> = HashMap::new();
    for src in [
        state.messages_by_thread.get(&tmap_key),
        state.voice_items_by_thread.get(&tmap_key),
    ]
    .into_iter()
    .flatten()
    {
        for msg in src {
            if msg.is_deleted || msg.is_recalled || msg.uid_from.is_empty() {
                continue;
            }
            map.entry(msg.uid_from.clone()).or_insert_with(|| {
                let fallback = if msg.sender_name.is_empty() {
                    msg.uid_from.as_str()
                } else {
                    msg.sender_name.as_str()
                };
                state.user_display_label(&msg.uid_from, fallback)
            });
        }
    }
    let mut list: Vec<(String, String)> = map.into_iter().collect();
    list.sort_by_cached_key(|(_, name)| fold_vietnamese(name));
    list
}

#[derive(Clone, Copy, PartialEq, Eq, Default)]
enum MediaDateFilterKind {
    #[default]
    All,
    Days7,
    Days30,
    Custom,
}

#[derive(Clone, Copy, PartialEq, Eq, Default)]
enum MediaFileTypeKind {
    #[default]
    All,
    Pdf,
    Word,
    Excel,
    Audio,
    Archive,
}

#[derive(Clone, Default)]
struct MediaExtraFilterState {
    date_kind: MediaDateFilterKind,
    from_input: String,
    to_input: String,
    from_ms: Option<i64>,
    to_ms: Option<i64>,
    date_error: Option<String>,
    file_type: MediaFileTypeKind,
}

impl MediaExtraFilterState {
    fn matches_ts(&self, raw_ts: i64) -> bool {
        let ts_ms = if raw_ts > 0 && raw_ts < 10_000_000_000 {
            raw_ts.saturating_mul(1000)
        } else {
            raw_ts
        };
        let now_ms = Utc::now().timestamp_millis();
        match self.date_kind {
            MediaDateFilterKind::All => true,
            MediaDateFilterKind::Days7 => ts_ms <= 0 || now_ms.saturating_sub(ts_ms) <= 7 * 86_400_000,
            MediaDateFilterKind::Days30 => {
                ts_ms <= 0 || now_ms.saturating_sub(ts_ms) <= 30 * 86_400_000
            }
            MediaDateFilterKind::Custom => {
                if let Some(f) = self.from_ms
                    && ts_ms < f
                {
                    return false;
                }
                if let Some(t) = self.to_ms
                    && ts_ms > t
                {
                    return false;
                }
                true
            }
        }
    }

    fn matches_file_ext(&self, ext: &str) -> bool {
        let e = ext.trim().to_ascii_lowercase();
        match self.file_type {
            MediaFileTypeKind::All => true,
            MediaFileTypeKind::Pdf => e == "pdf",
            MediaFileTypeKind::Word => matches!(e.as_str(), "doc" | "docx" | "rtf" | "odt"),
            MediaFileTypeKind::Excel => matches!(e.as_str(), "xls" | "xlsx" | "csv" | "ods"),
            MediaFileTypeKind::Audio => {
                matches!(e.as_str(), "mp3" | "wav" | "m4a" | "ogg" | "aac" | "flac" | "opus")
            }
            MediaFileTypeKind::Archive => matches!(e.as_str(), "zip" | "rar" | "7z" | "tar" | "gz" | "bz2"),
        }
    }
}

fn media_extra_filter_id(id_salt: &str, thread_id: &str) -> egui::Id {
    egui::Id::unique(("media_extra_filters", id_salt, thread_id))
}

fn read_media_extra_filters(
    ctx: &egui::Context,
    id_salt: &str,
    thread_id: &str,
) -> MediaExtraFilterState {
    ctx.data(|d| {
        d.get_temp::<MediaExtraFilterState>(media_extra_filter_id(id_salt, thread_id))
            .unwrap_or_default()
    })
}

fn parse_media_dmy_ms(raw: &str, end_of_day: bool) -> Result<Option<i64>, String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Ok(None);
    }
    let date = NaiveDate::parse_from_str(trimmed, "%d/%m/%Y")
        .map_err(|_| "Định dạng DD/MM/YYYY".to_string())?;
    let ndt = if end_of_day {
        date.and_hms_milli_opt(23, 59, 59, 999)
    } else {
        date.and_hms_milli_opt(0, 0, 0, 0)
    }
    .ok_or_else(|| "Ngày không hợp lệ".to_string())?;
    let local_dt = Local
        .from_local_datetime(&ndt)
        .single()
        .or_else(|| Local.from_local_datetime(&ndt).earliest())
        .or_else(|| Local.from_local_datetime(&ndt).latest())
        .ok_or_else(|| "Không quy đổi được ngày".to_string())?;
    Ok(Some(local_dt.timestamp_millis()))
}

pub(crate) fn draw_media_filter_bar(
    ui: &mut egui::Ui,
    state: &mut AppState,
    pal: &ZaloPalette,
    thread: &ThreadKey,
    id_salt: &str,
) {
    let lang = state.settings.ui_language.clone();
    let sender_popup_id = egui::Id::unique((id_salt, "sender_popup", &thread.thread_id));
    let sender_popup_open = Popup::is_id_open(ui.ctx(), sender_popup_id);
    let senders = if sender_popup_open || state.media_sender_filter.is_some() {
        collect_thread_media_senders(state, thread)
    } else {
        Vec::new()
    };
    let avail_w = ui.available_width();
    let show_sender_inline = avail_w >= 340.0;

    let draw_search_input = |ui: &mut egui::Ui, state: &mut AppState, w: f32| {
        ui.horizontal(|ui| {
            ui.spacing_mut().item_spacing.x = 4.0;
            let clear_w = if state.media_search_query.is_empty() {
                0.0
            } else {
                24.0
            };
            ui.add_sized(
                Vec2::new((w - clear_w).max(60.0), 28.0),
                TextEdit::singleline(&mut state.media_search_query)
                    .hint_text(tr(&lang, "Tìm kiếm theo tên, liên kết..."))
                    .margin(Margin::symmetric(8, 4)),
            );
            if !state.media_search_query.is_empty()
                && icons::icon_button(
                    ui,
                    Vec2::splat(24.0),
                    11.0,
                    IconKind::Close,
                    pal.text_muted,
                    pal.input_bg,
                    pal.hover_bg,
                    pal.selected_bg,
                    false,
                    6.0,
                    tr(&lang, "Xóa tìm kiếm"),
                )
                .clicked()
            {
                state.media_search_query.clear();
            }
        });
    };

    let draw_sender_picker = |ui: &mut egui::Ui, state: &mut AppState, w: f32| {
        let all_senders_lbl = tr(&lang, "Tất cả người gửi");
        let current_label = match state.media_sender_filter.as_deref() {
            Some(uid) => senders
                .iter()
                .find(|(u, _)| u == uid)
                .map(|(_, n)| n.clone())
                .unwrap_or_else(|| state.user_display_label(uid, uid)),
            None => all_senders_lbl.to_string(),
        };
        let btn = dropdown_button(
            ui,
            pal,
            &current_label,
            state.media_sender_filter.is_some(),
            Vec2::new(w, 28.0),
            theme::scaled_size(11.5),
            6.0,
        );
        Popup::menu(&btn)
            .id(sender_popup_id)
            .width(196.0)
            .show(|ui| {
                let fallback_senders;
                let sender_list: &[(String, String)] =
                    if sender_popup_open || state.media_sender_filter.is_some() {
                        &senders
                    } else {
                        fallback_senders = collect_thread_media_senders(state, thread);
                        &fallback_senders
                    };
                ScrollArea::vertical()
                    .id_salt((id_salt, "sender_scroll", thread.thread_id.as_str()))
                    .max_height(240.0)
                    .show(ui, |ui| {
                    let all_active = state.media_sender_filter.is_none();
                    if menu_check_row(ui, pal, all_senders_lbl, all_active).clicked() {
                        state.media_sender_filter = None;
                        ui.close();
                    }
                    if !sender_list.is_empty() {
                        ui.separator();
                    }
                    for (uid, name) in sender_list {
                        let active = state.media_sender_filter.as_deref() == Some(uid.as_str());
                        if menu_check_row(ui, pal, name, active).clicked() {
                            state.media_sender_filter = Some(uid.clone());
                            ui.close();
                        }
                    }
                });
            });
    };

    if show_sender_inline {
        ui.horizontal(|ui| {
            ui.spacing_mut().item_spacing.x = 6.0;
            let sender_w = 160.0_f32.min(avail_w * 0.42);
            let search_w = (avail_w - sender_w - 6.0).max(100.0);
            draw_search_input(ui, state, search_w);
            draw_sender_picker(ui, state, sender_w);
        });
    } else {
        draw_search_input(ui, state, avail_w);
        ui.add_space(4.0);
        draw_sender_picker(ui, state, avail_w);
    }

    let filter_id = media_extra_filter_id(id_salt, &thread.thread_id);
    let mut extra = ui
        .ctx()
        .data(|d| d.get_temp::<MediaExtraFilterState>(filter_id).unwrap_or_default());

    ui.add_space(4.0);
    ui.horizontal_wrapped(|ui| {
        ui.spacing_mut().item_spacing = Vec2::new(6.0, 4.0);

        let date_label = tr(
            &lang,
            match extra.date_kind {
                MediaDateFilterKind::All => "Ngày: Tất cả",
                MediaDateFilterKind::Days7 => "Ngày: 7 ngày",
                MediaDateFilterKind::Days30 => "Ngày: 30 ngày",
                MediaDateFilterKind::Custom => "Ngày: Tùy chọn",
            },
        );
        let date_btn = dropdown_button(
            ui,
            pal,
            date_label,
            extra.date_kind != MediaDateFilterKind::All,
            Vec2::new(118.0, 26.0),
            theme::scaled_size(11.0),
            6.0,
        );
        Popup::menu(&date_btn)
            .id(egui::Id::unique((id_salt, "date_popup", &thread.thread_id)))
            .width(160.0)
            .show(|ui| {
                for (dk, label) in [
                    (MediaDateFilterKind::All, "Tất cả"),
                    (MediaDateFilterKind::Days7, "7 ngày"),
                    (MediaDateFilterKind::Days30, "30 ngày"),
                    (MediaDateFilterKind::Custom, "Tùy chọn"),
                ] {
                    if menu_check_row(ui, pal, tr(&lang, label), extra.date_kind == dk).clicked() {
                        extra.date_kind = dk;
                        if dk != MediaDateFilterKind::Custom {
                            extra.from_ms = None;
                            extra.to_ms = None;
                            extra.date_error = None;
                        }
                        ui.close();
                    }
                }
            });

        let type_label = tr(
            &lang,
            match extra.file_type {
                MediaFileTypeKind::All => "Loại tệp: Tất cả",
                MediaFileTypeKind::Pdf => "Loại tệp: PDF",
                MediaFileTypeKind::Word => "Loại tệp: Word",
                MediaFileTypeKind::Excel => "Loại tệp: Excel",
                MediaFileTypeKind::Audio => "Loại tệp: Âm thanh",
                MediaFileTypeKind::Archive => "Loại tệp: Nén",
            },
        );
        let type_btn = dropdown_button(
            ui,
            pal,
            type_label,
            extra.file_type != MediaFileTypeKind::All,
            Vec2::new(124.0, 26.0),
            theme::scaled_size(11.0),
            6.0,
        );
        Popup::menu(&type_btn)
            .id(egui::Id::unique((id_salt, "type_popup", &thread.thread_id)))
            .width(160.0)
            .show(|ui| {
                for (ft, label) in [
                    (MediaFileTypeKind::All, "Tất cả"),
                    (MediaFileTypeKind::Pdf, "PDF"),
                    (MediaFileTypeKind::Word, "Word"),
                    (MediaFileTypeKind::Excel, "Excel"),
                    (MediaFileTypeKind::Audio, "Âm thanh"),
                    (MediaFileTypeKind::Archive, "Nén"),
                ] {
                    if menu_check_row(ui, pal, tr(&lang, label), extra.file_type == ft).clicked() {
                        extra.file_type = ft;
                        ui.close();
                    }
                }
            });
    });

    if extra.date_kind == MediaDateFilterKind::Custom {
        ui.add_space(4.0);
        ui.horizontal_wrapped(|ui| {
            ui.spacing_mut().item_spacing = Vec2::splat(4.0);
            ui.label(
                RichText::new(tr(&lang, "Từ:"))
                    .size(theme::scaled_size(11.0))
                    .color(pal.text_muted),
            );
            ui.add_sized(
                Vec2::new(82.0, 24.0),
                TextEdit::singleline(&mut extra.from_input).hint_text("DD/MM/YYYY"),
            );
            ui.label(
                RichText::new(tr(&lang, "Đến:"))
                    .size(theme::scaled_size(11.0))
                    .color(pal.text_muted),
            );
            ui.add_sized(
                Vec2::new(82.0, 24.0),
                TextEdit::singleline(&mut extra.to_input).hint_text("DD/MM/YYYY"),
            );
            if ui
                .add(
                    Button::new(theme::semibold(tr(&lang, "Lọc"), 11.0, Color32::WHITE))
                        .fill(pal.primary_btn_bg)
                        .corner_radius(CornerRadius::same(6))
                        .min_size(Vec2::new(0.0, 24.0)),
                )
                .on_hover_cursor(CursorIcon::PointingHand)
                .clicked()
            {
                match (
                    parse_media_dmy_ms(&extra.from_input, false),
                    parse_media_dmy_ms(&extra.to_input, true),
                ) {
                    (Ok(f), Ok(t)) => {
                        if let (Some(fv), Some(tv)) = (f, t)
                            && fv > tv
                        {
                            extra.date_error = Some(
                                tr(&lang, "Ngày bắt đầu phải <= ngày kết thúc").to_string(),
                            );
                        } else {
                            extra.from_ms = f;
                            extra.to_ms = t;
                            extra.date_error = None;
                        }
                    }
                    (Err(e), _) | (_, Err(e)) => {
                        extra.date_error = Some(tr(&lang, &e).to_string());
                    }
                }
            }
        });
        if let Some(ref err) = extra.date_error {
            ui.label(
                RichText::new(err)
                    .size(theme::scaled_size(10.5))
                    .color(pal.danger_red),
            );
        }
    }

    ui.ctx().data_mut(|d| d.insert_temp(filter_id, extra));
}

fn sender_and_query_match(
    state: &AppState,
    uid_from: &str,
    haystacks: &[&str],
) -> bool {
    if let Some(target_uid) = state.media_sender_filter.as_deref()
        && uid_from != target_uid
    {
        return false;
    }
    let q = fold_vietnamese(state.media_search_query.trim());
    if q.is_empty() {
        return true;
    }
    if !uid_from.is_empty() {
        let sender_name = fold_vietnamese(&state.user_display_label(uid_from, ""));
        if sender_name.contains(&q) {
            return true;
        }
    }
    haystacks
        .iter()
        .any(|text| !text.is_empty() && fold_vietnamese(text).contains(&q))
}

pub(crate) fn filter_shared_media(
    state: &AppState,
    items: &[SharedMediaItem],
) -> Vec<SharedMediaItem> {
    items
        .iter()
        .filter(|it| sender_and_query_match(state, &it.uid_from, &[&it.title]))
        .cloned()
        .collect()
}

pub(crate) fn filter_shared_files(
    state: &AppState,
    items: &[SharedFileItem],
) -> Vec<SharedFileItem> {
    items
        .iter()
        .filter(|it| sender_and_query_match(state, &it.uid_from, &[&it.name, &it.file_ext]))
        .cloned()
        .collect()
}

pub(crate) fn filter_shared_links(
    state: &AppState,
    items: &[SharedLinkItem],
) -> Vec<SharedLinkItem> {
    items
        .iter()
        .filter(|it| sender_and_query_match(state, &it.uid_from, &[&it.title, &it.url]))
        .cloned()
        .collect()
}

pub(crate) fn filter_voice_items(state: &AppState, items: &[DbMessage]) -> Vec<DbMessage> {
    items
        .iter()
        .filter(|m| sender_and_query_match(state, &m.uid_from, &[&m.sender_name, "tin nhan thoai"]))
        .cloned()
        .collect()
}

pub(crate) fn forward_shared_message_or_link(
    state: &mut AppState,
    thread: &ThreadKey,
    msg_id: Option<&str>,
    fallback_link_url: Option<&str>,
) {
    let found = msg_id.and_then(|mid| find_thread_message_by_id(state, thread, mid));
    let msg = found.or_else(|| {
        fallback_link_url.map(|url| DbMessage {
            thread_id: thread.thread_id.clone(),
            thread_type: thread.db_type(),
            msg_type: "webchat".to_string(),
            content_text: url.to_string(),
            ..Default::default()
        })
    });
    if let Some(msg) = msg {
        state.modal = ModalKind::ForwardMessage {
            msg,
            search: String::new(),
            selected_targets: Vec::new(),
            comment: String::new(),
        };
    } else {
        state.show_toast(
            tr(
                &state.settings.ui_language,
                "Không tìm thấy tin nhắn gốc để chuyển tiếp.",
            ),
            true,
        );
    }
}

pub(crate) fn draw_voice_list(
    ui: &mut egui::Ui,
    state: &mut AppState,
    runtime: &RuntimeHandle,
    pal: &ZaloPalette,
    thread: &ThreadKey,
    voice_items: &[DbMessage],
    max_items: usize,
) {
    let lang = state.settings.ui_language.clone();
    if voice_items.is_empty() {
        draw_empty_media_label(ui, pal, tr(&lang, "Chưa có tin nhắn thoại nào"));
        return;
    }

    let limit = if max_items == 0 {
        voice_items.len()
    } else {
        max_items
    };
    let is_share_blocked = is_thread_share_blocked(state, thread);
    let snap = state.audio_snapshot.clone();
    for (idx, msg) in voice_items.iter().take(limit).enumerate() {
        let att = parse_message_attachment(msg);
        let voice_id = if !msg.msg_id.is_empty() {
            msg.msg_id.as_str()
        } else {
            msg.cli_msg_id.as_str()
        };
        let duration_secs = (att.duration_ms as f32 / 1000.0).max(0.0);
        let is_active = !voice_id.is_empty()
            && snap.msg_id.as_deref() == Some(voice_id)
            && snap.is_playing;
        let is_playing_now = is_active && !snap.is_paused;
        let total_secs = if is_active && snap.duration_secs > 0.0 {
            snap.duration_secs
        } else {
            duration_secs
        };
        let dur_label = format_voice_secs(total_secs);
        let time_progress = if is_active {
            format!("{} / {dur_label}", format_voice_secs(snap.position_secs))
        } else {
            dur_label
        };
        let sender = if msg.uid_from.is_empty() {
            if msg.sender_name.is_empty() {
                tr(&lang, "Thành viên").to_string()
            } else {
                msg.sender_name.clone()
            }
        } else {
            let fallback = if msg.sender_name.is_empty() {
                msg.uid_from.as_str()
            } else {
                msg.sender_name.as_str()
            };
            state.user_display_label(&msg.uid_from, fallback)
        };
        let date_str = format_short_time(msg.ts);
        let title = format!("{sender} • {time_progress}");
        let voice_lbl = tr(&lang, "Tin nhắn thoại");
        let subtitle = if date_str.is_empty() {
            voice_lbl.to_string()
        } else {
            format!("{voice_lbl} • {date_str}")
        };

        ui.push_id(("voice_row", idx, voice_id), |ui| {
            let icon = if is_playing_now {
                IconKind::Pause
            } else {
                IconKind::Play
            };
            let resp = draw_media_row_card(ui, pal, icon, pal.accent_blue, &title, &subtitle);
            if resp.clicked() {
                if is_active {
                    runtime.send(UiCommand::ToggleVoicePause);
                } else if !att.url.is_empty() {
                    runtime.send(UiCommand::PlayVoiceMessage {
                        msg_id: voice_id.to_string(),
                        url: att.url.clone(),
                        duration_secs,
                    });
                }
            }
            resp.context_menu(|ui| {
                if ui
                    .button(if is_playing_now {
                        tr(&lang, "Tạm dừng")
                    } else {
                        tr(&lang, "Phát")
                    })
                    .clicked()
                {
                    if is_active {
                        runtime.send(UiCommand::ToggleVoicePause);
                    } else if !att.url.is_empty() {
                        runtime.send(UiCommand::PlayVoiceMessage {
                            msg_id: voice_id.to_string(),
                            url: att.url.clone(),
                            duration_secs,
                        });
                    }
                    ui.close();
                }
                if !att.url.is_empty() && ui.button(tr(&lang, "Lưu về máy...")).clicked() {
                    let default_filename = filename_from_url(&att.url)
                        .unwrap_or_else(|| format!("voice_{}.m4a", msg.ts.max(0)));
                    runtime.send(UiCommand::PickAndSaveMedia {
                        url: att.url.clone(),
                        default_filename,
                    });
                    ui.close();
                }
                if !att.url.trim().is_empty()
                    && ui
                        .add_enabled(!is_share_blocked, Button::new(tr(&lang, "Sao chép tệp")))
                        .clicked()
                {
                    let file_name = filename_from_url(&att.url)
                        .unwrap_or_else(|| format!("voice_{}.m4a", msg.ts.max(0)));
                    let fallback_urls = if !att.hd_url.trim().is_empty() && att.hd_url != att.url {
                        vec![att.hd_url.clone()]
                    } else {
                        Vec::new()
                    };
                    runtime.send(UiCommand::CopyFileToClipboard {
                        url: att.url.clone(),
                        fallback_urls,
                        file_name,
                        msg_id: (!voice_id.is_empty()).then(|| voice_id.to_string()),
                    });
                    ui.close();
                }
                if ui.button(tr(&lang, "Chuyển tiếp")).clicked() {
                    state.modal = ModalKind::ForwardMessage {
                        msg: msg.clone(),
                        search: String::new(),
                        selected_targets: Vec::new(),
                        comment: String::new(),
                    };
                    ui.close();
                }
                if !voice_id.is_empty() && ui.button(tr(&lang, "Đi tới tin nhắn")).clicked() {
                    jump_to_thread_message(state, runtime, thread, Some(voice_id), None);
                    ui.close();
                }
            });
            ui.add_space(6.0);
        });
    }
}

fn format_voice_secs(secs: f32) -> String {
    let whole = secs.round().max(0.0) as u64;
    let m = whole / 60;
    let s = whole % 60;
    format!("{m}:{s:02}")
}

fn normalize_store_delete_type(raw_media_type: &str) -> Option<&'static str> {
    let mt = raw_media_type.trim().to_ascii_lowercase();
    match mt.as_str() {
        "file" | "share.file" | "document" => Some("file"),
        "link" | "web" | "webcontent" | "chat.link" | "chat.webcontent" | "chat.webcontent.v2" => {
            Some("link")
        }
        "media" | "photo" | "image" | "video" | "gif" | "chat.photo" | "chat.video.msg"
        | "chat.gif" => Some("media"),
        _ => None,
    }
}

pub(crate) type SharedItemsTuple = (
    Vec<SharedMediaItem>,
    Vec<SharedFileItem>,
    Vec<SharedLinkItem>,
);

fn shared_items_fingerprint(msgs: &[DbMessage], store_items: &[DbMediaStoreItem]) -> u64 {
    let mut h = DefaultHasher::new();
    message_slice_fingerprint(msgs, &mut h);
    store_items.len().hash(&mut h);
    for s in store_items {
        s.item_id.hash(&mut h);
        s.ts.hash(&mut h);
        s.media_type.hash(&mut h);
    }
    h.finish()
}

pub(crate) fn collect_thread_shared_items_cached(
    ctx: &egui::Context,
    state: &mut AppState,
    thread: &ThreadKey,
) -> Arc<SharedItemsTuple> {
    let tmap_key = AppState::thread_map_key(&thread.thread_id, thread.thread_type);
    let lang = state.settings.ui_language.clone();
    let fp = {
        use std::hash::{Hash, Hasher};
        let msgs = state
            .messages_by_thread
            .get(&tmap_key)
            .map(Vec::as_slice)
            .unwrap_or(&[]);
        let store_items = state
            .media_store_by_thread
            .get(&tmap_key)
            .or_else(|| state.media_store_by_thread.get(&thread.thread_id))
            .map(Vec::as_slice)
            .unwrap_or(&[]);
        let mut h = std::collections::hash_map::DefaultHasher::new();
        shared_items_fingerprint(msgs, store_items).hash(&mut h);
        lang.hash(&mut h);
        h.finish()
    };
    let cache_id = egui::Id::unique("shared_items_cache");
    if let Some((cached_key, cached_fp, cached_arc)) =
        ctx.data(|d| d.get_temp::<(String, u64, Arc<SharedItemsTuple>)>(cache_id))
        && cached_key == tmap_key
        && cached_fp == fp
    {
        return cached_arc;
    }

    let thread_msgs = state
        .messages_by_thread
        .get(&tmap_key)
        .cloned()
        .unwrap_or_default();
    let parsed_atts: Vec<Arc<ParsedMessageAttachment>> = thread_msgs
        .iter()
        .map(|m| state.cached_parsed_attachment(m))
        .collect();
    let store_items = state
        .media_store_by_thread
        .get(&tmap_key)
        .or_else(|| state.media_store_by_thread.get(&thread.thread_id))
        .map(Vec::as_slice)
        .unwrap_or(&[]);
    let res = Arc::new(build_thread_shared_items(
        &thread_msgs,
        store_items,
        &lang,
        |idx, _| (*parsed_atts[idx]).clone(),
    ));
    ctx.data_mut(|d| d.insert_temp(cache_id, (tmap_key, fp, Arc::clone(&res))));
    res
}

pub(crate) fn collect_thread_shared_items(
    state: &AppState,
    thread: &ThreadKey,
) -> SharedItemsTuple {
    let tmap_key = AppState::thread_map_key(&thread.thread_id, thread.thread_type);
    let thread_msgs = state
        .messages_by_thread
        .get(&tmap_key)
        .map(Vec::as_slice)
        .unwrap_or(&[]);
    let store_items = state
        .media_store_by_thread
        .get(&tmap_key)
        .or_else(|| state.media_store_by_thread.get(&thread.thread_id))
        .map(Vec::as_slice)
        .unwrap_or(&[]);
    build_thread_shared_items(
        thread_msgs,
        store_items,
        &state.settings.ui_language,
        |_, msg| parse_message_attachment(msg),
    )
}

fn build_thread_shared_items<F>(
    thread_msgs: &[DbMessage],
    store_items: &[DbMediaStoreItem],
    lang: &str,
    mut parse_att: F,
) -> SharedItemsTuple
where
    F: FnMut(usize, &DbMessage) -> ParsedMessageAttachment,
{
    let mut media = Vec::new();
    let mut files = Vec::new();
    let mut links = Vec::new();

    let mut seen_media_urls = HashSet::new();
    let mut seen_file_urls = HashSet::new();
    let mut seen_link_urls = HashSet::new();
    let mut msg_id_by_url: HashMap<String, String> = HashMap::new();
    let mut uid_by_url: HashMap<String, String> = HashMap::new();

    for (idx, msg) in thread_msgs.iter().enumerate().rev() {
        if msg.is_recalled || msg.is_deleted {
            continue;
        }
        let msg_key_id = if !msg.msg_id.is_empty() {
            Some(msg.msg_id.clone())
        } else if !msg.cli_msg_id.is_empty() {
            Some(msg.cli_msg_id.clone())
        } else {
            None
        };
        let att = parse_att(idx, msg);
        match att.kind {
            AttachmentRenderKind::Image
            | AttachmentRenderKind::Gif
            | AttachmentRenderKind::Video => {
                let is_video = att.kind == AttachmentRenderKind::Video;
                let thumb_url = if !att.thumb_url.is_empty() {
                    att.thumb_url.clone()
                } else if !att.url.is_empty() {
                    att.url.clone()
                } else {
                    att.hd_url.clone()
                };
                let full_url = if !att.hd_url.is_empty() {
                    att.hd_url.clone()
                } else if !att.url.is_empty() {
                    att.url.clone()
                } else {
                    att.thumb_url.clone()
                };
                if !msg.uid_from.is_empty() {
                    if !full_url.is_empty() {
                        uid_by_url.insert(full_url.clone(), msg.uid_from.clone());
                    }
                    if !thumb_url.is_empty() {
                        uid_by_url.insert(thumb_url.clone(), msg.uid_from.clone());
                    }
                }
                if let Some(ref mid) = msg_key_id {
                    if !full_url.is_empty() {
                        msg_id_by_url.insert(full_url.clone(), mid.clone());
                    }
                    if !thumb_url.is_empty() {
                        msg_id_by_url.insert(thumb_url.clone(), mid.clone());
                    }
                }
                let dedup_key = if !full_url.is_empty() {
                    full_url.clone()
                } else {
                    thumb_url.clone()
                };
                if !dedup_key.is_empty() && seen_media_urls.insert(dedup_key) {
                    let title = if att.title.trim().is_empty() {
                        if is_video {
                            "Video.mp4".to_string()
                        } else {
                            String::new()
                        }
                    } else {
                        att.title
                    };
                    let duration = if is_video {
                        parse_video_duration_ms(&msg.content_json)
                    } else {
                        0
                    };
                    media.push(SharedMediaItem {
                        title,
                        thumb_url,
                        full_url,
                        is_video,
                        duration,
                        msg_id: msg_key_id,
                        ts: msg.ts,
                        uid_from: msg.uid_from.clone(),
                        store_item_id: None,
                        store_media_type: None,
                    });
                }
            }
            AttachmentRenderKind::File if !att.url.is_empty() => {
                if !msg.uid_from.is_empty() {
                    uid_by_url.insert(att.url.clone(), msg.uid_from.clone());
                }
                if let Some(ref mid) = msg_key_id {
                    msg_id_by_url.insert(att.url.clone(), mid.clone());
                }
                if seen_file_urls.insert(att.url.clone()) {
                    let name = if !att.title.trim().is_empty() {
                        att.title
                    } else {
                        tr(lang, "Tệp đính kèm").to_string()
                    };
                    files.push(SharedFileItem {
                        name,
                        url: att.url,
                        size: att.file_size,
                        file_ext: att.file_ext,
                        msg_id: msg_key_id,
                        ts: msg.ts,
                        uid_from: msg.uid_from.clone(),
                        store_item_id: None,
                        store_media_type: None,
                    });
                }
            }
            AttachmentRenderKind::Link if !att.url.is_empty() => {
                if !msg.uid_from.is_empty() {
                    uid_by_url.insert(att.url.clone(), msg.uid_from.clone());
                }
                if let Some(ref mid) = msg_key_id {
                    msg_id_by_url.insert(att.url.clone(), mid.clone());
                }
                if seen_link_urls.insert(att.url.clone()) {
                    let title = if !att.title.trim().is_empty() && att.title.trim() != att.url.trim()
                    {
                        att.title
                    } else {
                        link_title_from_url(&att.url)
                    };
                    links.push(SharedLinkItem {
                        title,
                        url: att.url,
                        msg_id: msg_key_id,
                        ts: msg.ts,
                        uid_from: msg.uid_from.clone(),
                        store_item_id: None,
                        store_media_type: None,
                    });
                }
            }
            AttachmentRenderKind::Text | AttachmentRenderKind::SystemOrOther => {
                if let Some(url) = extract_first_url(&msg.content_text) {
                    if !msg.uid_from.is_empty() {
                        uid_by_url.insert(url.clone(), msg.uid_from.clone());
                    }
                    if let Some(ref mid) = msg_key_id {
                        msg_id_by_url.insert(url.clone(), mid.clone());
                    }
                    if seen_link_urls.insert(url.clone()) {
                        let title = link_title_from_url(&url);
                        links.push(SharedLinkItem {
                            title,
                            url,
                            msg_id: msg_key_id,
                            ts: msg.ts,
                            uid_from: msg.uid_from.clone(),
                            store_item_id: None,
                            store_media_type: None,
                        });
                    }
                }
            }
            _ => {}
        }
    }

    for item in store_items {
        classify_store_item(
            item,
            lang,
            &msg_id_by_url,
            &uid_by_url,
            &mut media,
            &mut files,
            &mut links,
            &mut seen_media_urls,
            &mut seen_file_urls,
            &mut seen_link_urls,
        );
    }

    media.sort_by_key(|item| std::cmp::Reverse(item.ts));
    files.sort_by_key(|item| std::cmp::Reverse(item.ts));
    links.sort_by_key(|item| std::cmp::Reverse(item.ts));

    (media, files, links)
}

#[allow(clippy::too_many_arguments)]
fn classify_store_item(
    item: &DbMediaStoreItem,
    lang: &str,
    msg_id_by_url: &HashMap<String, String>,
    uid_by_url: &HashMap<String, String>,
    media: &mut Vec<SharedMediaItem>,
    files: &mut Vec<SharedFileItem>,
    links: &mut Vec<SharedLinkItem>,
    seen_media_urls: &mut HashSet<String>,
    seen_file_urls: &mut HashSet<String>,
    seen_link_urls: &mut HashSet<String>,
) {
    let mt = item.media_type.trim().to_ascii_lowercase();
    let full_url = if !item.url.trim().is_empty() {
        item.url.clone()
    } else {
        item.thumb_url.clone()
    };
    let thumb_url = if !item.thumb_url.trim().is_empty() {
        item.thumb_url.clone()
    } else {
        item.url.clone()
    };
    if full_url.trim().is_empty() {
        return;
    }

    let fallback_msg_id = (!item.item_id.trim().is_empty()).then(|| item.item_id.clone());
    let store_item_id = (!item.item_id.trim().is_empty()).then(|| item.item_id.clone());
    let store_media_type = normalize_store_delete_type(&item.media_type).map(str::to_string);
    let uid_from = uid_by_url
        .get(&full_url)
        .or_else(|| uid_by_url.get(&thumb_url))
        .cloned()
        .unwrap_or_default();

    if mt == "file" || mt == "share.file" || mt == "document" {
        if seen_file_urls.insert(full_url.clone()) {
            let name = if item.title.trim().is_empty() {
                filename_from_url(&full_url)
                    .unwrap_or_else(|| tr(lang, "Tệp đính kèm").to_string())
            } else {
                item.title.clone()
            };
            let ext = infer_file_ext(&name, &full_url, "");
            files.push(SharedFileItem {
                name,
                url: full_url.clone(),
                size: u64::try_from(item.file_size.max(0)).unwrap_or(0),
                file_ext: ext,
                msg_id: msg_id_by_url
                    .get(&full_url)
                    .cloned()
                    .or(fallback_msg_id),
                ts: item.ts,
                uid_from,
                store_item_id,
                store_media_type,
            });
        } else if let Some(existing) = files.iter_mut().find(|f| f.url == full_url)
            && existing.store_item_id.is_none()
        {
            existing.store_item_id = store_item_id;
            existing.store_media_type = store_media_type;
        }
        return;
    }

    if mt == "link"
        || mt == "web"
        || mt == "webcontent"
        || mt == "chat.link"
        || mt == "chat.webcontent"
        || mt == "chat.webcontent.v2"
    {
        if seen_link_urls.insert(full_url.clone()) {
            let title = if item.title.trim().is_empty() || item.title.trim() == full_url.trim() {
                link_title_from_url(&full_url)
            } else {
                item.title.clone()
            };
            links.push(SharedLinkItem {
                title,
                url: full_url.clone(),
                msg_id: msg_id_by_url
                    .get(&full_url)
                    .cloned()
                    .or(fallback_msg_id),
                ts: item.ts,
                uid_from,
                store_item_id,
                store_media_type,
            });
        } else if let Some(existing) = links.iter_mut().find(|l| l.url == full_url)
            && existing.store_item_id.is_none()
        {
            existing.store_item_id = store_item_id;
            existing.store_media_type = store_media_type;
        }
        return;
    }

    let is_video = mt == "video"
        || mt == "chat.video.msg"
        || (mt == "media" && (item.sub_type == 2 || item.duration > 0 || is_video_url(&full_url)));
    if is_video
        || mt == "media"
        || mt == "photo"
        || mt == "image"
        || mt == "gif"
        || mt == "chat.photo"
        || mt == "chat.gif"
    {
        if seen_media_urls.insert(full_url.clone()) {
            let title = if item.title.trim().is_empty() {
                if is_video {
                    "Video.mp4".to_string()
                } else {
                    String::new()
                }
            } else {
                item.title.clone()
            };
            let msg_id = msg_id_by_url
                .get(&full_url)
                .or_else(|| msg_id_by_url.get(&thumb_url))
                .cloned()
                .or(fallback_msg_id);
            media.push(SharedMediaItem {
                title,
                thumb_url,
                full_url,
                is_video,
                duration: item.duration,
                msg_id,
                ts: item.ts,
                uid_from,
                store_item_id,
                store_media_type,
            });
        } else if let Some(existing) = media
            .iter_mut()
            .find(|m| m.full_url == full_url || (!thumb_url.is_empty() && m.thumb_url == thumb_url))
            && existing.store_item_id.is_none()
        {
            existing.store_item_id = store_item_id;
            existing.store_media_type = store_media_type;
        }
    }
}

pub(crate) fn media_store_item_matches_tab(media_type: &str, tab: RightDrawerMediaTab) -> bool {
    let mt = media_type.trim().to_ascii_lowercase();
    match tab {
        RightDrawerMediaTab::Images => matches!(
            mt.as_str(),
            "media" | "photo" | "image" | "video" | "gif" | "chat.photo" | "chat.video.msg" | "chat.gif"
        ),
        RightDrawerMediaTab::Files => matches!(mt.as_str(), "file" | "share.file" | "document"),
        RightDrawerMediaTab::Links => matches!(
            mt.as_str(),
            "link" | "web" | "webcontent" | "chat.link" | "chat.webcontent" | "chat.webcontent.v2"
        ),
        RightDrawerMediaTab::Voice => matches!(mt.as_str(), "voice" | "chat.voice"),
    }
}

fn draw_media_tabs(
    ui: &mut egui::Ui,
    state: &mut AppState,
    runtime: &RuntimeHandle,
    pal: &ZaloPalette,
    thread: &ThreadKey,
) {
    let lang = state.settings.ui_language.clone();
    let tabs = [
        (RightDrawerMediaTab::Images, tr(&lang, "Ảnh/Video")),
        (RightDrawerMediaTab::Files, tr(&lang, "Tệp")),
        (RightDrawerMediaTab::Links, tr(&lang, "Liên kết")),
        (RightDrawerMediaTab::Voice, tr(&lang, "Thoại")),
    ];

    let total_w = ui.available_width();
    let tab_w = (total_w / 4.0).floor();
    let (bar_rect, _) = ui.allocate_exact_size(Vec2::new(total_w, 32.0), Sense::hover());

    if ui.is_rect_visible(bar_rect) {
        ui.painter().hline(
            bar_rect.x_range(),
            bar_rect.bottom() - 0.5,
            Stroke::new(1.0, pal.divider),
        );

        let mut active_bounds: Option<(f32, f32)> = None;

        for (idx, (tab, label)) in tabs.into_iter().enumerate() {
            let left = bar_rect.left() + idx as f32 * tab_w;
            let right = if idx == 3 {
                bar_rect.right()
            } else {
                left + tab_w
            };
            let tab_rect = Rect::from_min_max(
                Pos2::new(left, bar_rect.top()),
                Pos2::new(right, bar_rect.bottom()),
            );
            let active = state.right_drawer_tab == tab;
            let resp = ui
                .interact(tab_rect, ui.scope_id().with(("media_tab", idx)), Sense::click())
                .on_hover_cursor(CursorIcon::PointingHand);
            resp.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Button, true, label));

            let hov = motion::hover_t(ui.ctx(), resp.id, resp.hovered() && !active);
            let prs = motion::press_t(ui.ctx(), resp.id, resp.is_pointer_button_down_on());
            let act = motion::bool_t(
                ui.ctx(),
                resp.id.with("act"),
                active,
                motion::DUR_TAB_SLIDE,
                motion::ease_out_cubic,
            );
            let pill_rect = tab_rect.shrink2(Vec2::new(2.0, 2.0));
            let hover_fill = motion::lerp_color(Color32::TRANSPARENT, pal.hover_bg, hov);
            let tab_fill = motion::lerp_color(hover_fill, pal.selected_bg, prs * 0.65);
            if tab_fill != Color32::TRANSPARENT {
                let paint_rect = if prs > 0.005 {
                    motion::scale_rect_center(pill_rect, 1.0 - prs * 0.025)
                } else {
                    pill_rect
                };
                ui.painter()
                    .rect_filled(paint_rect, CornerRadius::same(6), tab_fill);
            }
            motion::paint_click_ripple(ui, &resp, pill_rect, 6.0, pal.accent_blue);

            let idle_text = motion::lerp_color(pal.text_secondary, pal.text_primary, hov);
            let text_color = motion::lerp_color(idle_text, pal.accent_blue, act);
            let text = if active {
                theme::semibold(label, 13.0, text_color)
            } else {
                RichText::new(label).size(theme::scaled_size(13.0)).color(text_color)
            };

            let mut tab_ui = ui.new_child(
                UiBuilder::new()
                    .max_rect(tab_rect)
                    .layout(Layout::centered_and_justified(egui::Direction::LeftToRight)),
            );
            tab_ui.add(Label::new(text).selectable(false).truncate());

            if active {
                active_bounds = Some((tab_rect.left() + 8.0, tab_rect.right() - 8.0));
            }

            if resp.clicked() {
                state.right_drawer_tab = tab;
                let tmap_key = AppState::thread_map_key(&thread.thread_id, thread.thread_type);
                if tab == RightDrawerMediaTab::Voice {
                    let voice_loaded_id = egui::Id::unique(("drawer_voice_loaded", &tmap_key));
                    ui.ctx().data_mut(|d| d.insert_temp(voice_loaded_id, true));
                    runtime.send(UiCommand::LoadThreadVoiceItems {
                        thread: thread.clone(),
                    });
                }
                let tab_tag = match tab {
                    RightDrawerMediaTab::Images => 0u8,
                    RightDrawerMediaTab::Files => 1,
                    RightDrawerMediaTab::Links => 2,
                    RightDrawerMediaTab::Voice => 3,
                };
                let media_ts_id =
                    egui::Id::unique(("drawer_media_fetch_ts", &tmap_key, tab_tag));
                let now_ms = Utc::now().timestamp_millis();
                ui.ctx().data_mut(|d| d.insert_temp(media_ts_id, now_ms));
                runtime.send(UiCommand::FetchMediaStorePage {
                    thread: thread.clone(),
                    media_type: tab,
                    last_id: None,
                });
            }
        }

        if let Some((active_left, active_right)) = active_bounds {
            let (slide_l, slide_r) = motion::slide_range(
                ui.ctx(),
                egui::Id::unique(("drawer_media_tab_line", &thread.thread_id)),
                active_left,
                active_right,
                motion::DUR_TAB_SLIDE,
            );
            ui.painter().hline(
                slide_l..=slide_r,
                bar_rect.bottom() - 1.0,
                Stroke::new(2.0, pal.accent_blue),
            );
        }
    }
}

fn draw_starred_shortcut_section(
    ui: &mut egui::Ui,
    state: &mut AppState,
    runtime: &RuntimeHandle,
    pal: &ZaloPalette,
    thread: &ThreadKey,
) {
    let lang = state.settings.ui_language.clone();
    let starred_lbl = tr(&lang, "Tin nhắn đã đánh dấu");
    let avail_w = ui.available_width();
    let (rect, resp) = ui.allocate_exact_size(Vec2::new(avail_w, 42.0), Sense::click());
    if ui.is_rect_visible(rect) {
        if resp.hovered() {
            ui.painter()
                .rect_filled(rect, CornerRadius::ZERO, pal.hover_bg);
        }
        let inner = rect.shrink2(Vec2::new(H_PAD, 0.0));
        let mut row_ui = ui.new_child(
            UiBuilder::new()
                .max_rect(inner)
                .layout(Layout::right_to_left(Align::Center)),
        );
        let (chev_rect, _) = row_ui.allocate_exact_size(Vec2::splat(20.0), Sense::hover());
        icons::paint_icon(
            row_ui.painter(),
            chev_rect.center(),
            14.0,
            IconKind::ChevronRight,
            pal.text_secondary,
        );

        let left_w = row_ui.available_width().max(40.0);
        row_ui.allocate_ui_with_layout(
            Vec2::new(left_w, 42.0),
            Layout::left_to_right(Align::Center),
            |ui| {
                ui.spacing_mut().item_spacing.x = 8.0;
                let (ic_r, _) = ui.allocate_exact_size(Vec2::splat(16.0), Sense::hover());
                icons::paint_icon(
                    ui.painter(),
                    ic_r.center(),
                    14.0,
                    IconKind::Tag,
                    pal.pin_amber,
                );
                ui.add(
                    Label::new(theme::semibold(starred_lbl, 13.5, pal.text_primary))
                        .selectable(false)
                        .truncate(),
                );
            },
        );
    }
    resp.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Button, true, starred_lbl));
    if resp.on_hover_cursor(CursorIcon::PointingHand).clicked() {
        ui.ctx().data_mut(|d| {
            d.insert_temp(
                egui::Id::unique("starred_modal_thread_ctx"),
                Some(thread.clone()),
            );
            d.insert_temp(egui::Id::unique("starred_modal_only_current"), true);
        });
        runtime.send(UiCommand::LoadStarredMessages);
        state.modal = ModalKind::StarredMessages {
            search: String::new(),
        };
    }
}

fn resolve_media_sender_label(state: &AppState, uid_from: &str) -> String {
    let trimmed = uid_from.trim();
    if trimmed.is_empty() {
        return String::new();
    }
    if trimmed == state.self_uid {
        return tr(&state.settings.ui_language, "Bạn").to_string();
    }
    state.user_display_label(trimmed, trimmed)
}

pub(crate) fn normalize_open_url(raw: &str) -> Option<String> {
    crate::ui::normalize_open_url(raw)
}

fn is_thread_share_blocked(state: &AppState, thread: &ThreadKey) -> bool {
    state.block_sharing_threads.contains(&thread.thread_id)
        || thread
            .thread_id
            .strip_prefix('g')
            .is_some_and(|stripped| state.block_sharing_threads.contains(stripped))
}

fn draw_images_grid(
    ui: &mut egui::Ui,
    state: &mut AppState,
    runtime: &RuntimeHandle,
    pal: &ZaloPalette,
    thread: &ThreadKey,
    shared_images: &[SharedMediaItem],
    can_delete_store: bool,
) {
    let lang = state.settings.ui_language.clone();
    if shared_images.is_empty() {
        draw_empty_media_label(ui, pal, tr(&lang, "Chưa có ảnh hoặc video nào"));
        return;
    }
    let is_share_blocked = is_thread_share_blocked(state, thread);

    let gallery_items: Vec<LightboxGalleryItem> = shared_images
        .iter()
        .filter(|it| !it.full_url.is_empty())
        .map(|it| LightboxGalleryItem {
            url: it.full_url.clone(),
            title: it.title.clone(),
            msg_id: it.msg_id.clone(),
            is_video: it.is_video,
            sender_name: resolve_media_sender_label(state, &it.uid_from),
            ts: it.ts,
            caption: String::new(),
        })
        .collect();

    let gap = 6.0;
    let cell = ((ui.available_width() - gap * 2.0) / 3.0)
        .floor()
        .clamp(80.0, 96.0);

    let items: Vec<&SharedMediaItem> = shared_images.iter().take(12).collect();
    for (row_idx, chunk) in items.chunks(3).enumerate() {
        ui.horizontal(|ui| {
            ui.spacing_mut().item_spacing.x = gap;
            for (col_idx, item) in chunk.iter().enumerate() {
                ui.push_id(("img_cell", row_idx, col_idx), |ui| {
                    let (cell_rect, resp) =
                        ui.allocate_exact_size(Vec2::splat(cell), Sense::click());
                    let thumb_key = avatar::image_key_for_url("msg_img", &item.thumb_url);
                    if !ui.is_sizing_pass() && ui.is_rect_visible(cell_rect.expand(160.0)) {
                        let _ = avatar::ensure_image_texture(
                            state,
                            runtime,
                            &thumb_key,
                            &item.thumb_url,
                        );
                    }

                    if ui.is_rect_visible(cell_rect) {
                        if let Some(tex) = state.get_texture_touch(&thumb_key) {
                            let uv = avatar::square_center_uv(tex.size_vec2());
                            egui::Image::new(&tex)
                                .uv(uv)
                                .fit_to_exact_size(Vec2::splat(cell))
                                .corner_radius(CornerRadius::same(6))
                                .paint_at(ui, cell_rect);
                        } else {
                            let bg = if resp.hovered() {
                                pal.hover_bg
                            } else {
                                pal.input_bg
                            };
                            ui.painter()
                                .rect_filled(cell_rect, CornerRadius::same(6), bg);
                            icons::paint_icon(
                                ui.painter(),
                                cell_rect.center(),
                                22.0,
                                if item.is_video {
                                    IconKind::VideoPlay
                                } else {
                                    IconKind::Image
                                },
                                pal.text_muted,
                            );
                        }

                        if item.is_video {
                            ui.painter().circle_filled(
                                cell_rect.center(),
                                13.0,
                                Color32::from_black_alpha(145),
                            );
                            icons::paint_icon(
                                ui.painter(),
                                Pos2::new(cell_rect.center().x + 1.0, cell_rect.center().y),
                                12.0,
                                IconKind::Play,
                                Color32::WHITE,
                            );

                            let dur_text = format_media_duration(item.duration);
                            if !dur_text.is_empty() {
                                let pill_rect = Rect::from_min_max(
                                    Pos2::new(cell_rect.right() - 40.0, cell_rect.bottom() - 20.0),
                                    Pos2::new(cell_rect.right() - 4.0, cell_rect.bottom() - 4.0),
                                );
                                ui.painter().rect_filled(
                                    pill_rect,
                                    CornerRadius::same(4),
                                    Color32::from_black_alpha(175),
                                );
                                ui.painter().text(
                                    pill_rect.center(),
                                    Align2::CENTER_CENTER,
                                    dur_text,
                                    FontId::proportional(theme::scaled_size(10.5)),
                                    Color32::WHITE,
                                );
                            }
                        }
                    }

                    let resp = resp.on_hover_cursor(CursorIcon::PointingHand);
                    if resp.clicked() {
                        open_shared_media_item(
                            state,
                            runtime,
                            thread,
                            item,
                            &thumb_key,
                            gallery_items.clone(),
                        );
                    }
                    resp.context_menu(|ui| {
                        if ui.button(tr(&lang, "Mở")).clicked() {
                            open_shared_media_item(
                                state,
                                runtime,
                                thread,
                                item,
                                &thumb_key,
                                gallery_items.clone(),
                            );
                            ui.close();
                        }
                        if ui.button(tr(&lang, "Lưu về máy...")).clicked() {
                            let default_filename = if item.is_video {
                                filename_from_url(&item.full_url)
                                    .unwrap_or_else(|| "video.mp4".to_string())
                            } else {
                                let trimmed = item.title.trim();
                                if trimmed.is_empty()
                                    || trimmed == tr(&lang, "Xem hình ảnh")
                                    || trimmed == "Xem hình ảnh"
                                    || trimmed == "View image"
                                {
                                    filename_from_url(&item.full_url)
                                        .filter(|f| f.contains('.'))
                                        .unwrap_or_default()
                                } else {
                                    trimmed.to_string()
                                }
                            };
                            runtime.send(UiCommand::PickAndSaveMedia {
                                url: item.full_url.clone(),
                                default_filename,
                            });
                            ui.close();
                        }
                        if !item.is_video
                            && ui
                                .add_enabled(
                                    !is_share_blocked,
                                    Button::new(tr(&lang, "Sao chép ảnh")),
                                )
                                .clicked()
                        {
                            let fallback_urls = if !item.thumb_url.trim().is_empty()
                                && item.thumb_url != item.full_url
                            {
                                vec![item.thumb_url.clone()]
                            } else {
                                Vec::new()
                            };
                            runtime.send(UiCommand::CopyImageToClipboard {
                                url: item.full_url.clone(),
                                fallback_urls,
                                msg_id: item.msg_id.clone(),
                                rotation_quarter_turns: 0,
                            });
                            ui.close();
                        }
                        if item.is_video
                            && !item.full_url.trim().is_empty()
                            && ui
                                .add_enabled(
                                    !is_share_blocked,
                                    Button::new(tr(&lang, "Sao chép tệp")),
                                )
                                .clicked()
                        {
                            let file_name = filename_from_url(&item.full_url)
                                .unwrap_or_else(|| "video.mp4".to_string());
                            runtime.send(UiCommand::CopyFileToClipboard {
                                url: item.full_url.clone(),
                                fallback_urls: Vec::new(),
                                file_name,
                                msg_id: item.msg_id.clone(),
                            });
                            ui.close();
                        }
                        if ui.button(tr(&lang, "Sao chép liên kết")).clicked() {
                            copy_text_to_clipboard(
                                state,
                                &item.full_url,
                                tr(&lang, "Đã sao chép liên kết."),
                                tr(&lang, "Không sao chép được liên kết"),
                            );
                            ui.close();
                        }
                        if let Some(mid) = item.msg_id.as_deref()
                            && ui.button(tr(&lang, "Chuyển tiếp")).clicked()
                        {
                            forward_shared_message_or_link(state, thread, Some(mid), None);
                            ui.close();
                        }
                        if let Some(mid) = item.msg_id.as_deref()
                            && ui.button(tr(&lang, "Đi tới tin nhắn")).clicked()
                        {
                            jump_to_thread_message(state, runtime, thread, Some(mid), None);
                            ui.close();
                        }
                        if can_delete_store
                            && let (Some(item_id), Some(media_type)) = (
                                item.store_item_id.as_deref(),
                                item.store_media_type.as_deref(),
                            )
                            && ui
                                .button(
                                    RichText::new(tr(&lang, "Xóa khỏi kho lưu trữ"))
                                        .color(pal.danger_red),
                                )
                                .clicked()
                        {
                            runtime.send(UiCommand::DeleteCloudMediaItem {
                                thread: thread.clone(),
                                media_type: media_type.to_string(),
                                item_id: item_id.to_string(),
                            });
                            ui.close();
                        }
                    });
                });
            }
        });
        ui.add_space(gap);
    }
}

fn open_shared_media_item(
    state: &mut AppState,
    runtime: &RuntimeHandle,
    thread: &ThreadKey,
    item: &SharedMediaItem,
    thumb_key: &str,
    gallery_items: Vec<LightboxGalleryItem>,
) {
    if item.is_video {
        let title = if !item.title.trim().is_empty() {
            item.title.clone()
        } else {
            filename_from_url(&item.full_url).unwrap_or_else(|| "Video".to_string())
        };
        let msg_id = item
            .msg_id
            .clone()
            .unwrap_or_else(|| item.full_url.clone());
        let mut vp =
            VideoPlayerState::new_loading(msg_id.clone(), item.full_url.clone(), title.clone())
                .with_gallery_items(gallery_items);
        let vol = state.settings.notification_volume.clamp(0.1, 1.0);
        vp.volume = vol;
        vp.pre_mute_volume = vol;
        state.video_player = Some(vp);
        state.modal = ModalKind::VideoPlayer;
        runtime.send(UiCommand::OpenVideoPlayer {
            msg_id,
            url: item.full_url.clone(),
            title,
        });
    } else {
        let hd_key = avatar::image_key_for_url("msg_hd", &item.full_url);
        let _ = avatar::ensure_image_texture(state, runtime, &hd_key, &item.full_url);
        let lb_key = if state.textures.contains_key(&hd_key) {
            hd_key
        } else {
            thumb_key.to_string()
        };
        let title = if item.title.trim().is_empty() {
            tr(&state.settings.ui_language, "Xem hình ảnh").to_string()
        } else {
            item.title.clone()
        };
        state.modal = ModalKind::ImageLightbox {
            title,
            url: item.full_url.clone(),
            image_key: lb_key,
            thread: Some(thread.clone()),
            msg_id: item.msg_id.clone(),
            zoom: 1.0,
            rotation_quarter_turns: 0,
            fullscreen: false,
            gallery_items,
        };
    }
}

fn draw_files_list(
    ui: &mut egui::Ui,
    state: &mut AppState,
    runtime: &RuntimeHandle,
    pal: &ZaloPalette,
    thread: &ThreadKey,
    shared_files: Vec<SharedFileItem>,
    can_delete_store: bool,
) {
    let lang = state.settings.ui_language.clone();
    if shared_files.is_empty() {
        draw_empty_media_label(ui, pal, tr(&lang, "Chưa có tệp nào"));
        return;
    }
    let is_share_blocked = is_thread_share_blocked(state, thread);

    let preview_label = tr(&lang, "Xem trước").to_string();
    for (idx, item) in shared_files.into_iter().take(15).enumerate() {
        ui.push_id(("file_row", idx), |ui| {
            let ext = infer_file_ext(&item.name, &item.url, &item.file_ext);
            let mut parts: Vec<String> = Vec::new();
            if item.size > 0 {
                parts.push(format_file_size(item.size));
            } else if !ext.is_empty() {
                parts.push(ext.to_uppercase());
            }
            let sender = resolve_media_sender_label(state, &item.uid_from);
            if !sender.is_empty() {
                parts.push(sender);
            }
            let date_str = format_short_time(item.ts);
            if !date_str.is_empty() {
                parts.push(date_str);
            }
            let meta_line = parts.join(" • ");

            let (resp, preview_clicked) =
                draw_file_row_card(ui, pal, &ext, &item.name, &meta_line, &preview_label);
            let cached_path = (!ui.is_sizing_pass() && ui.is_rect_visible(resp.rect))
                .then(|| state.resolve_cached_media_path(&item.url))
                .flatten();
            if preview_clicked {
                runtime.send(UiCommand::OpenDocumentPreview {
                    url: item.url.clone(),
                    filename: item.name.clone(),
                    title: item.name.clone(),
                });
            } else if resp.clicked() {
                runtime.send(UiCommand::DownloadAndOpenFile {
                    url: item.url.clone(),
                    filename: item.name.clone(),
                });
            }
            if resp.drag_started()
                && let Some(path) = cached_path
            {
                state.pending_drag_out = Some(vec![path]);
            }
            resp.context_menu(|ui| {
                if ui.button(tr(&lang, "Xem trước")).clicked() {
                    runtime.send(UiCommand::OpenDocumentPreview {
                        url: item.url.clone(),
                        filename: item.name.clone(),
                        title: item.name.clone(),
                    });
                    ui.close();
                }
                if ui.button(tr(&lang, "Mở")).clicked() {
                    runtime.send(UiCommand::DownloadAndOpenFile {
                        url: item.url.clone(),
                        filename: item.name.clone(),
                    });
                    ui.close();
                }
                if ui.button(tr(&lang, "Lưu về máy...")).clicked() {
                    runtime.send(UiCommand::PickAndSaveMedia {
                        url: item.url.clone(),
                        default_filename: item.name.clone(),
                    });
                    ui.close();
                }
                if !item.url.trim().is_empty()
                    && ui
                        .add_enabled(
                            !is_share_blocked,
                            Button::new(tr(&lang, "Sao chép tệp")),
                        )
                        .clicked()
                {
                    runtime.send(UiCommand::CopyFileToClipboard {
                        url: item.url.clone(),
                        fallback_urls: Vec::new(),
                        file_name: item.name.clone(),
                        msg_id: item.msg_id.clone(),
                    });
                    ui.close();
                }
                if ui.button(tr(&lang, "Sao chép liên kết")).clicked() {
                    copy_text_to_clipboard(
                        state,
                        &item.url,
                        tr(&lang, "Đã sao chép liên kết tệp."),
                        tr(&lang, "Không sao chép được liên kết"),
                    );
                    ui.close();
                }
                if let Some(mid) = item.msg_id.as_deref()
                    && ui.button(tr(&lang, "Chuyển tiếp")).clicked()
                {
                    forward_shared_message_or_link(state, thread, Some(mid), None);
                    ui.close();
                }
                if let Some(mid) = item.msg_id.as_deref()
                    && ui.button(tr(&lang, "Đi tới tin nhắn")).clicked()
                {
                    jump_to_thread_message(state, runtime, thread, Some(mid), None);
                    ui.close();
                }
                if can_delete_store
                    && let (Some(item_id), Some(media_type)) = (
                        item.store_item_id.as_deref(),
                        item.store_media_type.as_deref(),
                    )
                    && ui
                        .button(
                            RichText::new(tr(&lang, "Xóa khỏi kho lưu trữ"))
                                .color(pal.danger_red),
                        )
                        .clicked()
                {
                    runtime.send(UiCommand::DeleteCloudMediaItem {
                        thread: thread.clone(),
                        media_type: media_type.to_string(),
                        item_id: item_id.to_string(),
                    });
                    ui.close();
                }
            });
            ui.add_space(6.0);
        });
    }
}

fn draw_file_row_card(
    ui: &mut egui::Ui,
    pal: &ZaloPalette,
    file_ext: &str,
    title: &str,
    subtitle: &str,
    preview_label: &str,
) -> (egui::Response, bool) {
    let avail_w = ui.available_width();
    let (row_rect, resp) =
        ui.allocate_exact_size(Vec2::new(avail_w, 54.0), Sense::click_and_drag());
    let mut preview_clicked = false;

    if ui.is_rect_visible(row_rect) {
        let bg = if resp.hovered() {
            pal.hover_bg
        } else {
            pal.card_bg
        };
        ui.painter().rect(
            row_rect,
            CornerRadius::same(8),
            bg,
            Stroke::new(1.0, pal.border),
            StrokeKind::Inside,
        );

        let inner_rect = row_rect.shrink2(Vec2::new(10.0, 8.0));
        let preview_w = 64.0_f32;
        let preview_rect = Rect::from_min_size(
            Pos2::new(inner_rect.right() - preview_w, inner_rect.center().y - 12.0),
            Vec2::new(preview_w, 24.0),
        );
        let preview_resp = ui
            .interact(
                preview_rect,
                ui.scope_id().with("file_preview_btn"),
                Sense::click(),
            )
            .on_hover_cursor(CursorIcon::PointingHand);
        let preview_bg = if preview_resp.hovered() {
            pal.selected_bg
        } else {
            pal.input_bg
        };
        ui.painter().rect(
            preview_rect,
            CornerRadius::same(6),
            preview_bg,
            Stroke::new(1.0, pal.border),
            StrokeKind::Inside,
        );
        ui.painter().text(
            preview_rect.center(),
            Align2::CENTER_CENTER,
            preview_label,
            FontId::proportional(theme::scaled_size(10.5)),
            pal.accent_blue,
        );
        if preview_resp.clicked() {
            preview_clicked = true;
        }

        let left_rect = Rect::from_min_max(
            inner_rect.min,
            Pos2::new((preview_rect.left() - 6.0).max(inner_rect.left() + 40.0), inner_rect.max.y),
        );
        let mut row_ui = ui.new_child(
            UiBuilder::new()
                .max_rect(left_rect)
                .layout(Layout::left_to_right(Align::Center)),
        );

        let (badge_rect, _) = row_ui.allocate_exact_size(Vec2::new(32.0, 38.0), Sense::hover());
        icons::paint_file_type_badge(row_ui.painter(), badge_rect, file_ext);

        row_ui.add_space(8.0);
        let text_w = row_ui.available_width().max(40.0);
        row_ui.allocate_ui_with_layout(
            Vec2::new(text_w, 36.0),
            Layout::top_down(Align::LEFT),
            |ui| {
                ui.spacing_mut().item_spacing.y = 1.0;
                if subtitle.is_empty() {
                    ui.add_space(8.0);
                }
                ui.add(
                    Label::new(theme::semibold(title, 12.5, pal.text_primary))
                        .selectable(false)
                        .truncate(),
                );
                if !subtitle.is_empty() {
                    ui.add(
                        Label::new(RichText::new(subtitle).size(theme::scaled_size(11.0)).color(pal.text_muted))
                            .selectable(false)
                            .truncate(),
                    );
                }
            },
        );
    }

    (resp.on_hover_cursor(CursorIcon::PointingHand), preview_clicked)
}

fn draw_links_list(
    ui: &mut egui::Ui,
    state: &mut AppState,
    runtime: &RuntimeHandle,
    pal: &ZaloPalette,
    thread: &ThreadKey,
    shared_links: Vec<SharedLinkItem>,
    can_delete_store: bool,
) {
    let lang = state.settings.ui_language.clone();
    if shared_links.is_empty() {
        draw_empty_media_label(ui, pal, tr(&lang, "Chưa có liên kết nào"));
        return;
    }

    for (idx, item) in shared_links.into_iter().take(15).enumerate() {
        ui.push_id(("link_row", idx), |ui| {
            let open_url = normalize_open_url(&item.url);
            let lookup_key = open_url.as_deref().unwrap_or(item.url.as_str());
            let og = state
                .inline_link_previews
                .get(&item.url)
                .or_else(|| state.inline_link_previews.get(lookup_key))
                .cloned();
            if og.is_none()
                && state.settings.link_preview_enabled
                && let Some(ref target) = open_url
                && !state.inline_link_preview_requested.contains(target)
            {
                state.inline_link_preview_requested.insert(target.clone());
                runtime.send(UiCommand::FetchLinkPreviewForText {
                    url: target.clone(),
                });
            }

            let display_title = og
                .as_ref()
                .map(|p| p.data.title.trim())
                .filter(|t| !t.is_empty())
                .unwrap_or(item.title.as_str())
                .to_string();
            let thumb_url = og
                .as_ref()
                .map(|p| p.data.thumb.trim().to_string())
                .filter(|u| !u.is_empty());

            let mut meta_parts: Vec<String> = Vec::new();
            let sender = resolve_media_sender_label(state, &item.uid_from);
            if !sender.is_empty() {
                meta_parts.push(sender);
            }
            let date_str = format_short_time(item.ts);
            if !date_str.is_empty() {
                meta_parts.push(date_str);
            }
            let subtitle = if meta_parts.is_empty() {
                item.url.clone()
            } else {
                format!("{} • {}", meta_parts.join(" • "), item.url)
            };

            let resp = draw_link_row_card(
                ui,
                state,
                runtime,
                pal,
                thumb_url.as_deref(),
                &display_title,
                &subtitle,
            );
            if resp.clicked()
                && let Some(url) = open_url.clone()
            {
                crate::ui::open_url_in_app_or_browser(ui.ctx(), state, runtime, &url);
            }
            resp.context_menu(|ui| {
                if let Some(url) = open_url.clone()
                    && ui.button(tr(&lang, "Mở liên kết")).clicked()
                {
                    crate::ui::open_url_in_app_or_browser(ui.ctx(), state, runtime, &url);
                    ui.close();
                }
                if ui.button(tr(&lang, "Sao chép liên kết")).clicked() {
                    copy_text_to_clipboard(
                        state,
                        &item.url,
                        tr(&lang, "Đã sao chép liên kết."),
                        tr(&lang, "Không sao chép được liên kết"),
                    );
                    ui.close();
                }
                if ui.button(tr(&lang, "Chuyển tiếp")).clicked() {
                    forward_shared_message_or_link(
                        state,
                        thread,
                        item.msg_id.as_deref(),
                        Some(&item.url),
                    );
                    ui.close();
                }
                if let Some(mid) = item.msg_id.as_deref()
                    && ui.button(tr(&lang, "Đi tới tin nhắn")).clicked()
                {
                    jump_to_thread_message(state, runtime, thread, Some(mid), None);
                    ui.close();
                }
                if can_delete_store
                    && let (Some(item_id), Some(media_type)) = (
                        item.store_item_id.as_deref(),
                        item.store_media_type.as_deref(),
                    )
                    && ui
                        .button(
                            RichText::new(tr(&lang, "Xóa khỏi kho lưu trữ"))
                                .color(pal.danger_red),
                        )
                        .clicked()
                {
                    runtime.send(UiCommand::DeleteCloudMediaItem {
                        thread: thread.clone(),
                        media_type: media_type.to_string(),
                        item_id: item_id.to_string(),
                    });
                    ui.close();
                }
            });
            ui.add_space(6.0);
        });
    }
}

fn draw_link_row_card(
    ui: &mut egui::Ui,
    state: &mut AppState,
    runtime: &RuntimeHandle,
    pal: &ZaloPalette,
    thumb_url: Option<&str>,
    title: &str,
    subtitle: &str,
) -> egui::Response {
    let avail_w = ui.available_width();
    let (row_rect, resp) = ui.allocate_exact_size(Vec2::new(avail_w, 54.0), Sense::click());
    let on_screen = ui.is_rect_visible(row_rect);
    let near_vp = !ui.is_sizing_pass() && ui.is_rect_visible(row_rect.expand(160.0));
    let thumb_key = if on_screen || near_vp {
        thumb_url.map(|u| avatar::image_key_for_url("og_thumb", u))
    } else {
        None
    };
    if near_vp
        && let (Some(u), Some(key)) = (thumb_url, thumb_key.as_deref())
    {
        let _ = avatar::ensure_image_texture(state, runtime, key, u);
    }

    if on_screen {
        let thumb_tex = thumb_key
            .as_deref()
            .and_then(|key| state.get_texture_touch(key));
        let bg = if resp.hovered() {
            pal.hover_bg
        } else {
            pal.card_bg
        };
        ui.painter().rect(
            row_rect,
            CornerRadius::same(8),
            bg,
            Stroke::new(1.0, pal.border),
            StrokeKind::Inside,
        );

        let inner_rect = row_rect.shrink2(Vec2::new(10.0, 8.0));
        let mut row_ui = ui.new_child(
            UiBuilder::new()
                .max_rect(inner_rect)
                .layout(Layout::left_to_right(Align::Center)),
        );

        let (icon_rect, _) = row_ui.allocate_exact_size(Vec2::splat(36.0), Sense::hover());
        if let Some(tex) = thumb_tex.as_ref() {
            let uv = avatar::square_center_uv(tex.size_vec2());
            egui::Image::new(tex)
                .uv(uv)
                .fit_to_exact_size(Vec2::splat(36.0))
                .corner_radius(CornerRadius::same(6))
                .paint_at(&row_ui, icon_rect);
        } else {
            row_ui
                .painter()
                .rect_filled(icon_rect, CornerRadius::same(8), pal.input_bg);
            icons::paint_icon(
                row_ui.painter(),
                icon_rect.center(),
                18.0,
                IconKind::Link,
                pal.accent_blue,
            );
        }

        row_ui.add_space(8.0);
        let text_w = row_ui.available_width().max(40.0);
        row_ui.allocate_ui_with_layout(
            Vec2::new(text_w, 38.0),
            Layout::top_down(Align::LEFT),
            |ui| {
                ui.spacing_mut().item_spacing.y = 1.0;
                ui.add(
                    Label::new(theme::semibold(title, 12.5, pal.text_primary))
                        .selectable(false)
                        .truncate(),
                );
                if !subtitle.is_empty() {
                    ui.add(
                        Label::new(
                            RichText::new(subtitle)
                                .size(theme::scaled_size(11.0))
                                .color(pal.text_muted),
                        )
                        .selectable(false)
                        .truncate(),
                    );
                }
            },
        );
    }

    resp.on_hover_cursor(CursorIcon::PointingHand)
}

fn draw_media_row_card(
    ui: &mut egui::Ui,
    pal: &ZaloPalette,
    icon_kind: IconKind,
    icon_color: Color32,
    title: &str,
    subtitle: &str,
) -> egui::Response {
    let avail_w = ui.available_width();
    let (row_rect, resp) = ui.allocate_exact_size(Vec2::new(avail_w, 52.0), Sense::click());

    if ui.is_rect_visible(row_rect) {
        let bg = if resp.hovered() {
            pal.hover_bg
        } else {
            pal.card_bg
        };
        ui.painter().rect(
            row_rect,
            CornerRadius::same(8),
            bg,
            Stroke::new(1.0, pal.border),
            StrokeKind::Inside,
        );

        let inner_rect = row_rect.shrink2(Vec2::new(10.0, 8.0));
        let mut row_ui = ui.new_child(
            UiBuilder::new()
                .max_rect(inner_rect)
                .layout(Layout::left_to_right(Align::Center)),
        );

        let (icon_rect, _) = row_ui.allocate_exact_size(Vec2::splat(34.0), Sense::hover());
        row_ui
            .painter()
            .rect_filled(icon_rect, CornerRadius::same(8), pal.input_bg);
        icons::paint_icon(row_ui.painter(), icon_rect.center(), 18.0, icon_kind, icon_color);

        row_ui.add_space(8.0);
        let text_w = row_ui.available_width().max(40.0);
        row_ui.allocate_ui_with_layout(
            Vec2::new(text_w, 36.0),
            Layout::top_down(Align::LEFT),
            |ui| {
                ui.spacing_mut().item_spacing.y = 1.0;
                if subtitle.is_empty() {
                    ui.add_space(8.0);
                }
                ui.add(
                    Label::new(theme::semibold(title, 12.5, pal.text_primary))
                        .selectable(false)
                        .truncate(),
                );
                if !subtitle.is_empty() {
                    ui.add(
                        Label::new(RichText::new(subtitle).size(theme::scaled_size(11.0)).color(pal.text_muted))
                            .selectable(false)
                            .truncate(),
                    );
                }
            },
        );
    }

    resp.on_hover_cursor(CursorIcon::PointingHand)
}

fn draw_privacy_and_safety_section(
    ui: &mut egui::Ui,
    state: &mut AppState,
    runtime: &RuntimeHandle,
    pal: &ZaloPalette,
    thread: &ThreadKey,
    meta: &ThreadMeta,
) {
    if meta.is_cloud {
        return;
    }

    let lang = state.settings.ui_language.clone();
    let is_oa = thread.thread_type == ThreadType::User && state.user_is_oa(&thread.thread_id).0;
    let is_blocked = thread.thread_type == ThreadType::User
        && state
            .users
            .get(&thread.thread_id)
            .is_some_and(|u| u.is_blocked);

    Frame::new()
        .inner_margin(Margin::symmetric(H_PAD as i8, 10))
        .show(ui, |ui| {
            let avail_w = ui.available_width();
            ui.set_width(avail_w);
            ui.label(theme::semibold(
                tr(&lang, "Quyền riêng tư & An toàn"),
                14.0,
                pal.text_primary,
            ));
            ui.add_space(8.0);

            if (thread.thread_type == ThreadType::User && !meta.is_cloud)
                || thread.thread_type == ThreadType::Group
            {
                let is_group = thread.thread_type == ThreadType::Group;
                let is_waiting_ack = state.e2ee.is_thread_waiting(&thread.thread_id, is_group);
                let is_e2ee_enabled = state.e2ee.is_thread_enabled(&thread.thread_id, is_group);
                let member_count = if is_group {
                    state
                        .groups
                        .get(&thread.thread_id)
                        .map(group_member_count)
                        .unwrap_or(0)
                } else {
                    0
                };
                let exceeds_group_limit =
                    is_group && !is_waiting_ack && !is_e2ee_enabled && member_count > 10;
                let can_toggle = !exceeds_group_limit;
                let (status_text, status_color) = if is_waiting_ack {
                    (tr(&lang, "Đang chờ xác nhận"), pal.accent_blue)
                } else if is_e2ee_enabled {
                    (tr(&lang, "Đang bật"), pal.online_text)
                } else {
                    (tr(&lang, "Chưa bật"), pal.text_muted)
                };

                ui.horizontal(|ui| {
                    let (ic_r, _) = ui.allocate_exact_size(Vec2::splat(18.0), Sense::hover());
                    icons::paint_icon(
                        ui.painter(),
                        ic_r.center(),
                        15.0,
                        IconKind::Lock,
                        if is_waiting_ack {
                            pal.accent_blue
                        } else if is_e2ee_enabled {
                            pal.online_text
                        } else {
                            pal.text_secondary
                        },
                    );
                    ui.vertical(|ui| {
                        ui.spacing_mut().item_spacing.y = 1.0;
                        ui.label(
                            RichText::new(tr(&lang, "Mã hóa đầu cuối"))
                                .size(theme::scaled_size(13.0))
                                .color(pal.text_primary),
                        );
                        ui.label(
                            RichText::new(status_text)
                                .size(theme::scaled_size(11.5))
                                .color(status_color),
                        );
                    });
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        let (btn_lbl, btn_color) = if is_waiting_ack {
                            (tr(&lang, "Hủy yêu cầu"), pal.danger_red)
                        } else if is_e2ee_enabled {
                            (tr(&lang, "Tắt mã hóa"), pal.danger_red)
                        } else if exceeds_group_limit {
                            (tr(&lang, "Nâng cấp"), pal.text_muted)
                        } else {
                            (tr(&lang, "Nâng cấp"), pal.accent_blue)
                        };
                        let e2ee_resp = ui
                            .add_enabled(
                                can_toggle,
                                Button::new(
                                    RichText::new(btn_lbl)
                                        .size(theme::scaled_size(12.0))
                                        .color(btn_color),
                                )
                                .fill(pal.input_bg)
                                .stroke(Stroke::new(1.0, pal.border))
                                .corner_radius(CornerRadius::same(6)),
                            )
                            .on_hover_cursor(if can_toggle {
                                CursorIcon::PointingHand
                            } else {
                                CursorIcon::NotAllowed
                            })
                            .on_disabled_hover_text(tr(
                                &lang,
                                "Chỉ hỗ trợ nhóm tối đa 10 thành viên",
                            ));
                        e2ee_resp.widget_info(|| {
                            egui::WidgetInfo::labeled(egui::Role::Button, can_toggle, btn_lbl)
                        });
                        if can_toggle && e2ee_resp.clicked() {
                            if is_waiting_ack || is_e2ee_enabled {
                                if is_group {
                                    runtime.send(UiCommand::DisableGroupE2ee {
                                        group_id: thread.thread_id.clone(),
                                    });
                                } else {
                                    runtime.send(UiCommand::DisableThreadE2ee {
                                        peer_uid: thread.thread_id.clone(),
                                    });
                                }
                            } else if is_group {
                                runtime.send(UiCommand::UpgradeGroupE2ee {
                                    group_id: thread.thread_id.clone(),
                                });
                            } else {
                                runtime.send(UiCommand::UpgradeThreadE2ee {
                                    peer_uid: thread.thread_id.clone(),
                                });
                            }
                        }
                    });
                });
                ui.add_space(8.0);
            }

            ui.horizontal(|ui| {
                icons::paint_icon(
                    ui.painter(),
                    ui.cursor().min + Vec2::new(8.0, 12.0),
                    15.0,
                    IconKind::Timer,
                    pal.text_secondary,
                );
                ui.add_space(20.0);
                ui.label(
                    RichText::new(tr(&lang, "Tin nhắn tự xóa"))
                        .size(theme::scaled_size(13.0))
                        .color(pal.text_primary),
                );
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    let current_ttl = meta.auto_delete_ttl;
                    let ttl_resp = dropdown_button(
                        ui,
                        pal,
                        tr(&lang, format_ttl_label(current_ttl)),
                        current_ttl > 0,
                        Vec2::new(88.0, 26.0),
                        theme::scaled_size(12.5),
                        8.0,
                    );
                    Popup::menu(&ttl_resp).width(148.0).show(|ui| {
                        for &(ttl_ms, label) in TTL_OPTIONS {
                            let active = (ttl_ms == 0 && current_ttl <= 0) || current_ttl == ttl_ms;
                            if menu_check_row(ui, pal, tr(&lang, label), active).clicked() {
                                runtime.send(UiCommand::SetAutoDeleteTtl {
                                    thread: thread.clone(),
                                    ttl_ms,
                                });
                                ui.close();
                            }
                        }
                    });
                });
            });

            ui.add_space(8.0);

            let is_block_sharing = is_thread_share_blocked(state, thread);
            let mut block_sharing_val = is_block_sharing;
            ui.horizontal(|ui| {
                let (ic_r, _) = ui.allocate_exact_size(Vec2::splat(18.0), Sense::hover());
                icons::paint_icon(
                    ui.painter(),
                    ic_r.center(),
                    15.0,
                    IconKind::Shield,
                    pal.text_secondary,
                );
                if ui
                    .checkbox(
                        &mut block_sharing_val,
                        RichText::new(tr(&lang, "Chặn chia sẻ"))
                            .size(theme::scaled_size(13.0))
                            .color(pal.text_primary),
                    )
                    .on_hover_cursor(CursorIcon::PointingHand)
                    .changed()
                {
                    runtime.send(UiCommand::SetBlockSharing {
                        thread: thread.clone(),
                        blocked: block_sharing_val,
                    });
                }
            });
            if is_block_sharing {
                ui.horizontal(|ui| {
                    ui.add_space(22.0);
                    ui.add(
                        Label::new(
                            RichText::new(tr(
                                &lang,
                                "Cửa sổ tự động chống chụp màn hình khi mở hội thoại này.",
                            ))
                            .size(theme::scaled_size(11.5))
                            .color(pal.text_muted),
                        )
                        .wrap(),
                    );
                });
            }

            ui.add_space(8.0);

            let tmap_key = AppState::thread_map_key(&thread.thread_id, thread.thread_type);
            let cur_setting = state.translate_settings_by_thread.get(&tmap_key).cloned();
            let mut auto_translate = cur_setting.as_ref().is_some_and(|s| s.auto_enabled);
            let cur_des_lang = cur_setting
                .as_ref()
                .map(|s| s.des_lang.as_str())
                .filter(|s| !s.is_empty())
                .unwrap_or_else(|| {
                    let fallback = state.settings.translate_target_lang.trim();
                    if fallback.is_empty() { "vi" } else { fallback }
                })
                .to_string();
            let cur_src_lang = cur_setting
                .as_ref()
                .map(|s| s.src_lang.as_str())
                .filter(|s| !s.is_empty() && *s != cur_des_lang)
                .unwrap_or("auto")
                .to_string();

            ui.horizontal(|ui| {
                let (ic_r, _) = ui.allocate_exact_size(Vec2::splat(18.0), Sense::hover());
                icons::paint_icon(
                    ui.painter(),
                    ic_r.center(),
                    15.0,
                    IconKind::Translate,
                    if auto_translate {
                        pal.accent_blue
                    } else {
                        pal.text_secondary
                    },
                );
                if ui
                    .checkbox(
                        &mut auto_translate,
                        RichText::new(tr(&lang, "Tự động dịch hội thoại"))
                            .size(theme::scaled_size(13.0))
                            .color(pal.text_primary),
                    )
                    .on_hover_cursor(CursorIcon::PointingHand)
                    .changed()
                {
                    let updated = zalo_proto::models::TranslateSetting {
                        thread_id: thread.thread_id.clone(),
                        thread_type: if thread.thread_type == ThreadType::Group {
                            1
                        } else {
                            0
                        },
                        auto_enabled: auto_translate,
                        src_lang: cur_src_lang.clone(),
                        des_lang: cur_des_lang.clone(),
                    };
                    state
                        .translate_settings_by_thread
                        .insert(tmap_key.clone(), updated);
                    runtime.send(UiCommand::UpdateTranslateSetting {
                        thread: thread.clone(),
                        auto_enabled: auto_translate,
                        src_lang: cur_src_lang.clone(),
                        des_lang: cur_des_lang.clone(),
                    });
                }
            });

            ui.add_space(4.0);
            let active_lang_label = zalo_proto::SUPPORTED_TRANSLATE_LANGS
                .iter()
                .find(|(code, _)| *code == cur_des_lang)
                .map(|(_, label)| *label)
                .unwrap_or_else(|| tr(&lang, "Tiếng Việt"));
            ui.allocate_ui_with_layout(
                Vec2::new(avail_w, 26.0),
                Layout::left_to_right(Align::Center),
                |ui| {
                    ui.add_space(24.0);
                    ui.label(
                        RichText::new(tr(&lang, "Ngôn ngữ dịch"))
                            .size(theme::scaled_size(12.0))
                            .color(pal.text_secondary),
                    );
                    let drop_w = ui.available_width().max(118.0);
                    ui.allocate_ui_with_layout(
                        Vec2::new(drop_w, 26.0),
                        Layout::right_to_left(Align::Center),
                        |ui| {
                            let lang_resp = dropdown_button(
                                ui,
                                pal,
                                active_lang_label,
                                auto_translate,
                                Vec2::new(118.0, 26.0),
                                theme::scaled_size(12.0),
                                8.0,
                            );
                            Popup::menu(&lang_resp).width(156.0).show(|ui| {
                                for &(code, label) in zalo_proto::SUPPORTED_TRANSLATE_LANGS {
                                    let active = cur_des_lang == code;
                                    if menu_check_row(ui, pal, label, active).clicked() {
                                        let next_src = if cur_src_lang == code {
                                            "auto".to_string()
                                        } else {
                                            cur_src_lang.clone()
                                        };
                                        let updated = zalo_proto::models::TranslateSetting {
                                            thread_id: thread.thread_id.clone(),
                                            thread_type: if thread.thread_type == ThreadType::Group {
                                                1
                                            } else {
                                                0
                                            },
                                            auto_enabled: auto_translate,
                                            src_lang: next_src.clone(),
                                            des_lang: code.to_string(),
                                        };
                                        state
                                            .translate_settings_by_thread
                                            .insert(tmap_key.clone(), updated);
                                        runtime.send(UiCommand::UpdateTranslateSetting {
                                            thread: thread.clone(),
                                            auto_enabled: auto_translate,
                                            src_lang: next_src,
                                            des_lang: code.to_string(),
                                        });
                                        ui.close();
                                    }
                                }
                            });
                        },
                    );
                },
            );

            ui.add_space(8.0);

            let sync_active = state.mobile_sync.is_active();
            let sync_this_thread =
                sync_active && state.mobile_sync.target_thread.as_ref() == Some(thread);
            let sync_lbl = if sync_this_thread {
                state
                    .mobile_sync
                    .display_text()
                    .map(str::to_string)
                    .unwrap_or_else(|| {
                        tr(&lang, "Đang đồng bộ tin nhắn cuộc trò chuyện...").to_string()
                    })
            } else if sync_active {
                tr(&lang, "Đang đồng bộ từ điện thoại...").to_string()
            } else {
                tr(&lang, "Đồng bộ lịch sử từ điện thoại").to_string()
            };
            let sync_resp = theme::action_button(
                ui,
                !sync_active,
                Button::new(
                    RichText::new(&sync_lbl)
                        .size(theme::scaled_size(13.0))
                        .color(if sync_active {
                            pal.text_muted
                        } else {
                            pal.accent_blue
                        }),
                )
                .fill(pal.input_bg)
                .stroke(Stroke::new(1.0, pal.border))
                .corner_radius(CornerRadius::same(8))
                .min_size(Vec2::new(avail_w, 34.0)),
            );
            sync_resp.widget_info(|| {
                egui::WidgetInfo::labeled(egui::Role::Button, !sync_active, &sync_lbl)
            });
            if !sync_active && sync_resp.clicked() {
                runtime.send(UiCommand::RequestConversationMobileSync(thread.clone()));
            }

            ui.add_space(8.0);

            let export_lbl = tr(&lang, "Xuất lịch sử trò chuyện");
            let export_resp = ui
                .add_sized(
                    Vec2::new(avail_w, 34.0),
                    Button::new(
                        RichText::new(export_lbl)
                            .size(theme::scaled_size(13.0))
                            .color(pal.text_primary),
                    )
                    .fill(pal.input_bg)
                    .stroke(Stroke::new(1.0, pal.border))
                    .corner_radius(CornerRadius::same(8)),
                )
                .on_hover_cursor(CursorIcon::PointingHand);
            export_resp.widget_info(|| {
                egui::WidgetInfo::labeled(egui::Role::Button, true, export_lbl)
            });
            if export_resp.clicked() {
                runtime.send(UiCommand::ExportThreadMessagesJson {
                    thread: thread.clone(),
                });
            }

            ui.add_space(8.0);

            let hide_text = if meta.is_hidden {
                tr(&lang, "Bỏ ẩn trò chuyện")
            } else {
                tr(&lang, "Ẩn trò chuyện")
            };
            let hide_resp = ui
                .add_sized(
                    Vec2::new(avail_w, 34.0),
                    Button::new(
                        RichText::new(hide_text)
                            .size(theme::scaled_size(13.0))
                            .color(pal.hidden_lock_accent),
                    )
                    .fill(pal.input_bg)
                    .stroke(Stroke::new(1.0, pal.border))
                    .corner_radius(CornerRadius::same(8)),
                )
                .on_hover_cursor(CursorIcon::PointingHand);
            hide_resp.widget_info(|| {
                egui::WidgetInfo::labeled(egui::Role::Button, true, hide_text)
            });
            if hide_resp.clicked() {
                if meta.is_hidden {
                    runtime.send(UiCommand::SetConversationHidden {
                        thread: thread.clone(),
                        hidden: false,
                    });
                } else if state.hidden_pin_md5.is_none() {
                    state.modal = ModalKind::HiddenPinSetup {
                        target_thread: Some(thread.clone()),
                        pin_input: String::new(),
                        confirm_pin: String::new(),
                        is_reset: false,
                    };
                } else {
                    runtime.send(UiCommand::SetConversationHidden {
                        thread: thread.clone(),
                        hidden: true,
                    });
                }
            }

            if thread.thread_type == ThreadType::User {
                ui.add_space(8.0);
                let report_lbl = tr(&lang, "Báo xấu");
                let report_resp = ui
                    .add_sized(
                        Vec2::new(avail_w, 34.0),
                        Button::new(
                            RichText::new(report_lbl)
                                .size(theme::scaled_size(13.0))
                                .color(pal.danger_red),
                        )
                        .fill(pal.input_bg)
                        .stroke(Stroke::new(1.0, pal.border))
                        .corner_radius(CornerRadius::same(8)),
                    )
                    .on_hover_cursor(CursorIcon::PointingHand);
                report_resp.widget_info(|| {
                    egui::WidgetInfo::labeled(egui::Role::Button, true, report_lbl)
                });
                if report_resp.clicked() {
                    state.modal = ModalKind::ReportAbuse {
                        target_uid: thread.thread_id.clone(),
                        display_name: meta.title.clone(),
                    };
                }
                if !is_oa {
                    ui.add_space(8.0);
                    if is_blocked {
                        let unblock_lbl = tr(&lang, "Bỏ chặn người này");
                        let unblock_resp = ui
                            .add_sized(
                                Vec2::new(avail_w, 34.0),
                                Button::new(
                                    RichText::new(unblock_lbl)
                                        .size(theme::scaled_size(13.0))
                                        .color(pal.accent_blue),
                                )
                                .fill(pal.input_bg)
                                .stroke(Stroke::new(1.0, pal.border))
                                .corner_radius(CornerRadius::same(8)),
                            )
                            .on_hover_cursor(CursorIcon::PointingHand);
                        unblock_resp.widget_info(|| {
                            egui::WidgetInfo::labeled(egui::Role::Button, true, unblock_lbl)
                        });
                        if unblock_resp.clicked() {
                            runtime.send(UiCommand::UnblockUser(thread.thread_id.clone()));
                        }
                    } else {
                        let block_lbl = tr(&lang, "Chặn người này");
                        let block_resp = ui
                            .add_sized(
                                Vec2::new(avail_w, 34.0),
                                Button::new(
                                    RichText::new(block_lbl)
                                        .size(theme::scaled_size(13.0))
                                        .color(pal.danger_red),
                                )
                                .fill(pal.input_bg)
                                .stroke(Stroke::new(1.0, pal.border))
                                .corner_radius(CornerRadius::same(8)),
                            )
                            .on_hover_cursor(CursorIcon::PointingHand);
                        block_resp.widget_info(|| {
                            egui::WidgetInfo::labeled(egui::Role::Button, true, block_lbl)
                        });
                        if block_resp.clicked() {
                            state.modal = ModalKind::Confirm(ConfirmAction::BlockUser {
                                uid: thread.thread_id.clone(),
                                name: meta.title.clone(),
                            });
                        }
                    }
                }
            }
        });
}

fn draw_danger_actions(
    ui: &mut egui::Ui,
    state: &mut AppState,
    pal: &ZaloPalette,
    thread: &ThreadKey,
    is_cloud: bool,
) {
    let lang = state.settings.ui_language.clone();
    let is_friend = thread.thread_type == ThreadType::User
        && !is_cloud
        && state
            .users
            .get(&thread.thread_id)
            .is_some_and(|u| u.is_friend);

    if is_cloud && !is_friend && thread.thread_type != ThreadType::Group {
        return;
    }

    Frame::new()
        .inner_margin(Margin::symmetric(H_PAD as i8, 12))
        .show(ui, |ui| {
            let avail_w = ui.available_width();
            ui.set_width(avail_w);

            let mut any_above = false;
            if !is_cloud {
                any_above = true;
                let clear_lbl = tr(&lang, "Xóa lịch sử trò chuyện");
                let clear_resp = ui
                    .add_sized(
                        Vec2::new(avail_w, 36.0),
                        Button::new(
                            RichText::new(clear_lbl)
                                .size(theme::scaled_size(13.0))
                                .color(pal.danger_red),
                        )
                        .fill(pal.input_bg)
                        .stroke(Stroke::new(1.0, pal.border))
                        .corner_radius(CornerRadius::same(8)),
                    )
                    .on_hover_cursor(CursorIcon::PointingHand);
                clear_resp.widget_info(|| {
                    egui::WidgetInfo::labeled(egui::Role::Button, true, clear_lbl)
                });
                if clear_resp.clicked() {
                    state.modal = ModalKind::Confirm(ConfirmAction::ClearHistory(thread.clone()));
                }
            }

            if is_friend {
                if any_above {
                    ui.add_space(8.0);
                }
                any_above = true;
                let unfriend_lbl = tr(&lang, "Hủy kết bạn");
                let unfriend_resp = ui
                    .add_sized(
                        Vec2::new(avail_w, 36.0),
                        Button::new(
                            RichText::new(unfriend_lbl)
                                .size(theme::scaled_size(13.0))
                                .color(pal.danger_red),
                        )
                        .fill(pal.input_bg)
                        .stroke(Stroke::new(1.0, pal.border))
                        .corner_radius(CornerRadius::same(8)),
                    )
                    .on_hover_cursor(CursorIcon::PointingHand);
                unfriend_resp.widget_info(|| {
                    egui::WidgetInfo::labeled(egui::Role::Button, true, unfriend_lbl)
                });
                if unfriend_resp.clicked() {
                    state.modal =
                        ModalKind::Confirm(ConfirmAction::RemoveFriend(thread.thread_id.clone()));
                }
            }

            if thread.thread_type == ThreadType::Group {
                let group_opt = state.groups.get(&thread.thread_id);
                let is_owner = group_opt.is_some_and(|g| {
                    !state.self_uid.is_empty() && g.creator_id == state.self_uid
                });
                let member_count = group_opt.map(group_member_count).unwrap_or(0);
                let owner_must_transfer = is_owner && member_count > 1;

                if any_above {
                    ui.add_space(8.0);
                }
                if is_owner {
                    let group_id = thread.thread_id.clone();
                    let disperse_lbl = tr(&lang, "Giải tán nhóm");
                    let disperse_resp = ui
                        .add_sized(
                            Vec2::new(avail_w, 36.0),
                            Button::new(theme::semibold(disperse_lbl, 13.0, pal.danger_red))
                                .fill(pal.input_bg)
                                .stroke(Stroke::new(1.0, pal.danger_red.gamma_multiply(0.5)))
                                .corner_radius(CornerRadius::same(8)),
                        )
                        .on_hover_cursor(CursorIcon::PointingHand);
                    disperse_resp.widget_info(|| {
                        egui::WidgetInfo::labeled(egui::Role::Button, true, disperse_lbl)
                    });
                    if disperse_resp.clicked() {
                        state.modal =
                            ModalKind::Confirm(ConfirmAction::DisperseGroup(group_id));
                    }
                    ui.add_space(8.0);
                }

                let leave_lbl = tr(&lang, "Rời nhóm");
                if owner_must_transfer {
                    let leave_resp = theme::action_button(
                        ui,
                        false,
                        Button::new(theme::semibold(leave_lbl, 13.5, pal.text_muted))
                            .fill(pal.input_bg)
                            .stroke(Stroke::new(1.0, pal.border))
                            .corner_radius(CornerRadius::same(8))
                            .min_size(Vec2::new(avail_w, 36.0)),
                    )
                    .on_disabled_hover_text(tr(
                        &lang,
                        "Trưởng nhóm cần chuyển quyền trước khi rời nhóm",
                    ));
                    leave_resp.widget_info(|| {
                        egui::WidgetInfo::labeled(egui::Role::Button, false, leave_lbl)
                    });
                    ui.add_space(4.0);
                    ui.add(
                        Label::new(
                            RichText::new(tr(
                                &lang,
                                "Trưởng nhóm cần chuyển quyền trước khi rời nhóm.",
                            ))
                            .size(theme::scaled_size(11.5))
                            .color(pal.text_muted),
                        )
                        .selectable(false)
                        .wrap(),
                    );
                } else {
                    let leave_resp = ui
                        .add_sized(
                            Vec2::new(avail_w, 36.0),
                            Button::new(theme::semibold(leave_lbl, 13.5, Color32::WHITE))
                                .fill(pal.danger_btn_bg)
                                .stroke(Stroke::NONE)
                                .corner_radius(CornerRadius::same(8)),
                        )
                        .on_hover_cursor(CursorIcon::PointingHand);
                    leave_resp.widget_info(|| {
                        egui::WidgetInfo::labeled(egui::Role::Button, true, leave_lbl)
                    });
                    if leave_resp.clicked() {
                        state.modal = ModalKind::Confirm(ConfirmAction::LeaveGroup {
                            group_id: thread.thread_id.clone(),
                            silent: false,
                        });
                    }
                }
            }
        });
}

fn draw_compact_group_row(
    ui: &mut egui::Ui,
    state: &mut AppState,
    runtime: &RuntimeHandle,
    avatar_url: &str,
    title: &str,
    subtitle: &str,
    collage_group_id: Option<&str>,
) -> egui::Response {
    let pal = &theme::resolve_palette(
        state.theme,
        state.settings.accent_preset,
        state.settings.high_contrast_override,
    );
    let avail_w = ui.available_width();
    let (row_rect, mut resp) = ui.allocate_exact_size(Vec2::new(avail_w, 46.0), Sense::click());
    let on_screen = ui.is_rect_visible(row_rect);
    let near_vp = !ui.is_sizing_pass() && ui.is_rect_visible(row_rect.expand(160.0));
    if near_vp && let Some(gid) = collage_group_id {
        ensure_group_collage_textures(state, runtime, gid);
    }

    if on_screen {
        let hovered = ui.rect_contains_pointer(row_rect);
        let fill = if hovered { pal.hover_bg } else { pal.card_bg };
        ui.painter().rect(
            row_rect,
            CornerRadius::same(8),
            fill,
            Stroke::new(1.0, pal.border),
            StrokeKind::Inside,
        );

        let inner = row_rect.shrink2(Vec2::new(8.0, 6.0));
        let mut row_ui = ui.new_child(
            UiBuilder::new()
                .max_rect(inner)
                .layout(Layout::left_to_right(Align::Center)),
        );
        let av_resp = if let Some(gid) = collage_group_id {
            let tiles = state.group_member_tiles(gid);
            avatar::draw_group_collage_avatar(&mut row_ui, 32.0, &tiles, title)
        } else {
            avatar::draw_avatar_on(
                &mut row_ui,
                state,
                runtime,
                pal,
                avatar_url,
                title,
                32.0,
                false,
                false,
                fill,
            )
        };
        resp |= av_resp;
        row_ui.add_space(8.0);
        let rem_w = row_ui.available_width().max(40.0);
        row_ui.allocate_ui_with_layout(
            Vec2::new(rem_w, 34.0),
            Layout::top_down(Align::LEFT),
            |ui| {
                ui.spacing_mut().item_spacing.y = 1.0;
                ui.add(
                    Label::new(theme::semibold(title, 12.5, pal.text_primary))
                        .selectable(false)
                        .truncate(),
                );
                ui.add(
                    Label::new(RichText::new(subtitle).size(theme::scaled_size(11.0)).color(pal.text_muted))
                        .selectable(false)
                        .truncate(),
                );
            },
        );
    }

    resp.on_hover_cursor(CursorIcon::PointingHand)
}

fn draw_collapsible_header(
    ui: &mut egui::Ui,
    pal: &ZaloPalette,
    title: &str,
    expanded: bool,
) -> egui::Response {
    let avail_w = ui.available_width();
    let (rect, resp) = ui.allocate_exact_size(Vec2::new(avail_w, 42.0), Sense::click());
    if ui.is_rect_visible(rect) {
        let hov = motion::hover_t(ui.ctx(), resp.id, resp.hovered());
        let prs = motion::press_t(ui.ctx(), resp.id, resp.is_pointer_button_down_on());
        let hover_fill = motion::lerp_color(Color32::TRANSPARENT, pal.hover_bg, hov);
        let fill = motion::lerp_color(hover_fill, pal.selected_bg, prs * 0.65);
        if fill != Color32::TRANSPARENT {
            ui.painter().rect_filled(rect, CornerRadius::ZERO, fill);
        }
        motion::paint_click_ripple(ui, &resp, rect, 0.0, pal.accent_blue);

        let inner = rect.shrink2(Vec2::new(H_PAD, 0.0));
        let mut hdr_ui = ui.new_child(
            UiBuilder::new()
                .max_rect(inner)
                .layout(Layout::right_to_left(Align::Center)),
        );

        let (chev_rect, _) = hdr_ui.allocate_exact_size(Vec2::splat(20.0), Sense::hover());
        let rot_t = motion::bool_t(
            ui.ctx(),
            resp.id.with("chev"),
            expanded,
            motion::DUR_HOVER,
            motion::ease_out_cubic,
        );
        let angle = rot_t * std::f32::consts::FRAC_PI_2;
        let (sin_a, cos_a) = angle.sin_cos();
        let center = chev_rect.center();
        let rotate_pt = |x: f32, y: f32| -> Pos2 {
            Pos2::new(
                center.x + x * cos_a - y * sin_a,
                center.y + x * sin_a + y * cos_a,
            )
        };
        hdr_ui.painter().add(egui::Shape::line(
            vec![
                rotate_pt(-2.5, -5.0),
                rotate_pt(2.5, 0.0),
                rotate_pt(-2.5, 5.0),
            ],
            Stroke::new(1.5, pal.text_secondary),
        ));

        let title_w = hdr_ui.available_width().max(40.0);
        hdr_ui.allocate_ui_with_layout(
            Vec2::new(title_w, 42.0),
            Layout::left_to_right(Align::Center),
            |ui| {
                ui.add(
                    Label::new(theme::semibold(title, 14.0, pal.text_primary))
                        .selectable(false)
                        .truncate(),
                );
            },
        );
    }
    resp.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Button, true, title));
    resp.on_hover_cursor(CursorIcon::PointingHand)
}

fn draw_section_gap(ui: &mut egui::Ui, pal: &ZaloPalette, glass: bool) {
    let avail_w = ui.available_width();
    let (rect, _) = ui.allocate_exact_size(Vec2::new(avail_w, 7.0), Sense::hover());
    if ui.is_rect_visible(rect) {
        if !glass {
            ui.painter()
                .rect_filled(rect, CornerRadius::ZERO, pal.chat_bg);
        }
        ui.painter().hline(
            rect.x_range(),
            rect.top() + 0.5,
            Stroke::new(1.0, pal.divider),
        );
        ui.painter().hline(
            rect.x_range(),
            rect.bottom() - 0.5,
            Stroke::new(1.0, pal.divider),
        );
    }
}

fn draw_empty_media_label(ui: &mut egui::Ui, pal: &ZaloPalette, text: &str) {
    ui.add_space(10.0);
    ui.vertical_centered(|ui| {
        ui.label(RichText::new(text).size(theme::scaled_size(12.5)).color(pal.text_muted));
    });
    ui.add_space(6.0);
}

pub(crate) fn copy_text_to_clipboard(
    state: &mut AppState,
    text: &str,
    ok_msg: &str,
    err_msg: &str,
) {
    match arboard::Clipboard::new().and_then(|mut cb| cb.set_text(text.to_string())) {
        Ok(()) => state.show_toast(ok_msg, false),
        Err(_) => state.show_toast(err_msg, true),
    }
}

fn is_locked_hidden_thread(state: &AppState, key: &ThreadKey) -> bool {
    let now_ms = Utc::now().timestamp_millis();
    if state.is_hidden_unlocked(now_ms) {
        return false;
    }
    state.conversations.iter().any(|c| {
        c.is_hidden && c.thread_id == key.thread_id && c.thread_type == key.db_type()
    })
}

pub(crate) fn jump_to_thread_message(
    state: &mut AppState,
    runtime: &RuntimeHandle,
    thread: &ThreadKey,
    msg_id: Option<&str>,
    cli_msg_id: Option<i64>,
) {
    if is_locked_hidden_thread(state, thread) {
        return;
    }
    state.selected_thread = Some(thread.clone());
    state.nav_tab = NavTab::Messages;
    state.in_chat_search_open = false;
    state.in_chat_search_query.clear();
    state.in_chat_search_results.clear();

    let clean_msg_id = msg_id
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string);
    let highlight_target = clean_msg_id
        .clone()
        .or_else(|| cli_msg_id.map(|c| c.to_string()));
    if let Some(target_id) = highlight_target {
        let now_ms = Utc::now().timestamp_millis();
        state.scroll_to_msg_id = Some(target_id.clone());
        state.highlight_msg_id = Some((target_id, now_ms + 4_000));
    }

    runtime.send(UiCommand::JumpToMessage {
        thread: thread.clone(),
        msg_id: clean_msg_id,
        cli_msg_id,
    });
}

pub(crate) fn open_group_management(
    state: &mut AppState,
    runtime: &RuntimeHandle,
    group_id: &str,
    tab: GroupMgmtTab,
) {
    state.modal = ModalKind::GroupManagement {
        group_id: group_id.to_string(),
        tab,
        pending_loading: true,
        blocked_loading: true,
        pending: Vec::new(),
        blocked: Vec::new(),
        confirm_owner_uid: None,
        setting_draft: None,
    };
    runtime.send(UiCommand::LoadGroupPendingMembers(group_id.to_string()));
    runtime.send(UiCommand::LoadGroupBlockedMembers(group_id.to_string()));
    runtime.send(UiCommand::FetchGroupLink(group_id.to_string()));
}

pub(crate) fn default_reminder_date_time(hours_from_now: i32) -> (String, String) {
    let dt = Local::now() + chrono::Duration::hours(i64::from(hours_from_now.max(1)));
    (
        dt.format("%d/%m/%Y").to_string(),
        dt.format("%H:%M").to_string(),
    )
}

fn reminder_date_time_from_ts(ts: i64) -> (String, String) {
    if ts <= 0 {
        return default_reminder_date_time(1);
    }
    let ts_ms = if ts < 10_000_000_000 {
        ts.saturating_mul(1000)
    } else {
        ts
    };
    Local
        .timestamp_millis_opt(ts_ms)
        .single()
        .map(|dt| (dt.format("%d/%m/%Y").to_string(), dt.format("%H:%M").to_string()))
        .unwrap_or_else(|| default_reminder_date_time(1))
}

pub(crate) fn parse_pending_approve_uids(pending_approve_json: &str) -> Vec<String> {
    if pending_approve_json.trim().is_empty() {
        return Vec::new();
    }
    serde_json::from_str::<GroupInfoPendingApprove>(pending_approve_json)
        .map(|p| p.uids)
        .unwrap_or_default()
}

pub(crate) fn parse_board_text(params_json: &str, fallback: &str) -> String {
    let trimmed = params_json.trim();
    if trimmed.is_empty() {
        return fallback.to_string();
    }
    if let Ok(val) = serde_json::from_str::<serde_json::Value>(trimmed)
        && let Some(obj) = val.as_object()
    {
        for key in ["title", "question", "message", "content"] {
            if let Some(s) = obj.get(key).and_then(|v| v.as_str()).map(str::trim)
                && !s.is_empty()
            {
                return s.to_string();
            }
        }
    }
    if !trimmed.starts_with('{') {
        return trimmed.to_string();
    }
    fallback.to_string()
}

fn format_reminder_time(ts: i64) -> String {
    if ts <= 0 {
        return String::new();
    }
    let ts_ms = if ts < 10_000_000_000 {
        ts.saturating_mul(1000)
    } else {
        ts
    };
    Local
        .timestamp_millis_opt(ts_ms)
        .single()
        .map(|dt| dt.format("%H:%M • %d/%m/%Y").to_string())
        .unwrap_or_else(|| format_short_time(ts_ms))
}

fn group_member_count(g: &DbGroup) -> i32 {
    g.total_member
        .max(g.member_ids.len() as i32)
        .max(g.members.len() as i32)
}

fn link_title_from_url(url: &str) -> String {
    let trimmed = url
        .trim()
        .strip_prefix("https://")
        .or_else(|| url.trim().strip_prefix("http://"))
        .unwrap_or(url.trim());
    let host = trimmed.split('/').next().unwrap_or(trimmed);
    if host.is_empty() {
        url.to_string()
    } else {
        host.to_string()
    }
}

pub(crate) fn is_video_url(url: &str) -> bool {
    let lower = url
        .split('?')
        .next()
        .unwrap_or(url)
        .to_ascii_lowercase();
    lower.ends_with(".mp4")
        || lower.ends_with(".mov")
        || lower.ends_with(".mkv")
        || lower.ends_with(".webm")
        || lower.ends_with(".avi")
}

pub(crate) fn filename_from_url(url: &str) -> Option<String> {
    let clean = url.split('?').next().unwrap_or(url).trim();
    let name = clean.rsplit('/').next()?.trim();
    if name.is_empty() {
        None
    } else {
        Some(name.to_string())
    }
}

pub(crate) fn infer_file_ext(name: &str, url: &str, explicit: &str) -> String {
    let e = explicit.trim().trim_start_matches('.');
    if !e.is_empty() {
        return e.to_string();
    }
    if let Some((_, ext)) = name.rsplit_once('.')
        && !ext.is_empty()
        && ext.len() <= 6
    {
        return ext.to_string();
    }
    let clean_url = url.split('?').next().unwrap_or(url);
    if let Some((_, ext)) = clean_url.rsplit_once('.')
        && !ext.is_empty()
        && ext.len() <= 6
        && !ext.contains('/')
    {
        return ext.to_string();
    }
    String::new()
}

fn parse_video_duration_ms(content_json: &str) -> i64 {
    let Ok(val) = serde_json::from_str::<serde_json::Value>(content_json) else {
        return 0;
    };
    let params = match val.get("params") {
        Some(serde_json::Value::String(s)) => {
            serde_json::from_str::<serde_json::Value>(s).unwrap_or(serde_json::Value::Null)
        }
        Some(other) => other.clone(),
        None => serde_json::Value::Null,
    };
    params
        .get("duration")
        .or_else(|| val.get("duration"))
        .and_then(|v| v.as_i64().or_else(|| v.as_str().and_then(|s| s.parse().ok())))
        .unwrap_or(0)
}

pub(crate) fn dropdown_button(
    ui: &mut egui::Ui,
    pal: &ZaloPalette,
    text: &str,
    active: bool,
    min_size: Vec2,
    font_size: f32,
    radius: f32,
) -> egui::Response {
    let fg = if active {
        pal.accent_blue
    } else {
        pal.text_secondary
    };
    let font = FontId::proportional(font_size);
    let galley = ui
        .painter()
        .layout_no_wrap(text.to_string(), font, fg);
    let pad_l = 10.0;
    let arrow_space = 22.0;
    let target_w = min_size
        .x
        .max(galley.size().x + pad_l + arrow_space)
        .min(ui.available_width().max(min_size.x.min(ui.available_width())));
    let height = min_size.y.max(26.0);
    let (rect, resp) = ui.allocate_exact_size(Vec2::new(target_w, height), Sense::click());
    if ui.is_rect_visible(rect) {
        let hov = motion::hover_t(ui.ctx(), resp.id, resp.hovered());
        let prs = motion::press_t(ui.ctx(), resp.id, resp.is_pointer_button_down_on());
        let hover_fill = motion::lerp_color(pal.input_bg, pal.hover_bg, hov);
        let fill = motion::lerp_color(hover_fill, pal.selected_bg, prs * 0.7);
        let target_border = if active {
            pal.accent_blue
        } else {
            pal.control_border
        };
        let border = motion::lerp_color(
            target_border,
            pal.accent_blue,
            (hov * 0.35).max(prs * 0.65),
        );
        let corner = CornerRadius::same(radius.clamp(0.0, 255.0) as u8);
        let paint_rect = if prs > 0.005 {
            motion::scale_rect_center(rect, motion::lerp_f32(1.0, 0.97, prs))
        } else {
            rect
        };
        ui.painter().rect(
            paint_rect,
            corner,
            fill,
            Stroke::new(1.0, border),
            StrokeKind::Inside,
        );
        motion::paint_click_ripple(ui, &resp, paint_rect, radius, pal.accent_blue);
        let text_clip = Rect::from_min_max(
            paint_rect.left_top(),
            Pos2::new(
                (paint_rect.right() - arrow_space).max(paint_rect.left() + 8.0),
                paint_rect.bottom(),
            ),
        );
        let painter = ui.painter().with_clip_rect(text_clip);
        painter.galley(
            Pos2::new(
                paint_rect.left() + pad_l,
                paint_rect.center().y - galley.size().y * 0.5,
            ),
            galley,
            fg,
        );
        icons::paint_icon(
            ui.painter(),
            Pos2::new(paint_rect.right() - 11.0, paint_rect.center().y),
            11.0,
            IconKind::ChevronDown,
            fg,
        );
    }
    resp.on_hover_cursor(CursorIcon::PointingHand)
}

pub(crate) fn menu_check_row(
    ui: &mut egui::Ui,
    pal: &ZaloPalette,
    text: &str,
    selected: bool,
) -> egui::Response {
    let w = ui.available_width().max(132.0);
    let (rect, resp) = ui.allocate_exact_size(Vec2::new(w, 28.0), Sense::click());
    if ui.is_rect_visible(rect) {
        let hov = motion::hover_t(ui.ctx(), resp.id, resp.hovered());
        let prs = motion::press_t(ui.ctx(), resp.id, resp.is_pointer_button_down_on());
        let base_bg = if selected {
            pal.selected_bg.gamma_multiply(0.55)
        } else {
            Color32::TRANSPARENT
        };
        let hover_bg = motion::lerp_color(base_bg, pal.hover_bg, hov);
        let bg = motion::lerp_color(hover_bg, pal.selected_bg, prs * 0.75);
        let paint_rect = if prs > 0.005 {
            motion::scale_rect_center(rect, motion::lerp_f32(1.0, 0.97, prs))
        } else {
            rect
        };
        if bg != Color32::TRANSPARENT {
            ui.painter()
                .rect_filled(paint_rect, CornerRadius::same(6), bg);
        }
        motion::paint_click_ripple(ui, &resp, paint_rect, 6.0, pal.accent_blue);
        if selected {
            icons::paint_icon(
                ui.painter(),
                Pos2::new(paint_rect.left() + 13.0, paint_rect.center().y),
                12.0,
                IconKind::Check,
                pal.accent_blue,
            );
        }
        let fg = if selected {
            pal.accent_blue
        } else {
            pal.text_primary
        };
        let font = if selected {
            FontId::new(theme::scaled_size(12.5), egui::FontFamily::Name(theme::FONT_SEMIBOLD.into()))
        } else {
            FontId::proportional(theme::scaled_size(12.5))
        };
        let galley = ui
            .painter()
            .layout_no_wrap(text.to_string(), font, fg);
        let clip = Rect::from_min_max(
            Pos2::new(paint_rect.left() + 26.0, paint_rect.top()),
            Pos2::new(
                (paint_rect.right() - 8.0).max(paint_rect.left() + 30.0),
                paint_rect.bottom(),
            ),
        );
        ui.painter().with_clip_rect(clip).galley(
            Pos2::new(paint_rect.left() + 26.0, paint_rect.center().y - galley.size().y * 0.5),
            galley,
            fg,
        );
    }
    resp.on_hover_cursor(CursorIcon::PointingHand)
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn icon_label_button(
    ui: &mut egui::Ui,
    icon: Option<IconKind>,
    text: &str,
    font_size: f32,
    fg: Color32,
    fill: Color32,
    stroke: Stroke,
    min_size: Vec2,
) -> egui::Response {
    let font = FontId::proportional(font_size);
    let galley = ui
        .painter()
        .layout_no_wrap(text.to_string(), font, fg);
    let icon_w = if icon.is_some() { 15.0 } else { 0.0 };
    let w = min_size.x.max(galley.size().x + icon_w + 18.0);
    let h = min_size.y.max(24.0);
    let (rect, resp) = ui.allocate_exact_size(Vec2::new(w, h), Sense::click());
    if ui.is_rect_visible(rect) {
        let hov = motion::hover_t(ui.ctx(), resp.id, resp.hovered());
        let prs = motion::press_t(ui.ctx(), resp.id, resp.is_pointer_button_down_on());
        let hover_fill = motion::lerp_color(fill, fg, hov * 0.08);
        let actual_fill = motion::lerp_color(hover_fill, fg, prs * 0.14);
        let paint_rect = if prs > 0.005 {
            motion::scale_rect_center(rect, motion::lerp_f32(1.0, 0.97, prs))
        } else {
            rect
        };
        ui.painter().rect(
            paint_rect,
            CornerRadius::same(6),
            actual_fill,
            stroke,
            StrokeKind::Inside,
        );
        motion::paint_click_ripple(ui, &resp, paint_rect, 6.0, fg);
        let content_w = galley.size().x + icon_w;
        let start_x = paint_rect.center().x - content_w * 0.5;
        let text_x = if let Some(kind) = icon {
            icons::paint_icon(
                ui.painter(),
                Pos2::new(start_x + 5.5, paint_rect.center().y),
                11.0,
                kind,
                fg,
            );
            start_x + icon_w
        } else {
            start_x
        };
        ui.painter().galley(
            Pos2::new(text_x, paint_rect.center().y - galley.size().y * 0.5),
            galley,
            fg,
        );
    }
    resp.on_hover_cursor(CursorIcon::PointingHand)
}

pub(crate) fn format_media_duration(duration: i64) -> String {
    if duration <= 0 {
        return String::new();
    }
    let secs = if duration >= 1000 {
        duration / 1000
    } else {
        duration
    };
    let mins = secs / 60;
    let rem_secs = secs % 60;
    format!("{mins}:{rem_secs:02}")
}
