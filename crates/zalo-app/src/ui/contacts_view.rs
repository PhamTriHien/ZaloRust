use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Mutex};

use chrono::{Datelike, Duration, Local, NaiveDate, NaiveTime, TimeZone, Utc};
use egui::{
    Align, Align2, Button, Color32, CornerRadius, CursorIcon, FontFamily, FontId, Frame, Key,
    Label, Layout, Margin, Popup, PopupCloseBehavior, Pos2, Rect, RichText, ScrollArea,
    Sense, Shape, Stroke, StrokeKind, TextEdit, TextFormat, UiBuilder, Vec2, text::LayoutJob,
};
use zalo_proto::models::{
    CreateTodoInput, GroupInvitationItem, SentFriendRequestItem, ThreadType, TodoItem,
};
use zalo_store::{DbGroup, DbMediaStoreItem, DbMessage, DbUser, fold_vietnamese, thread_type};

use crate::i18n::tr;
use crate::runtime::RuntimeHandle;
use crate::state::{
    AppState, AttachmentRenderKind, CloudMediaFilter, ConfirmAction, ContactsSubTab,
    IncomingFriendRequest, LightboxGalleryItem, ModalKind, NavTab, RightDrawerMediaTab, ThreadKey,
    TodoFilterTab, UiCommand, UserPresenceStatus, UserStatusBadge, VideoPlayerState,
    format_file_size, format_short_time, format_user_presence_label,
};
use crate::theme::{self, ZaloPalette};
use crate::ui::avatar;
use crate::ui::conversation_list::{
    label_display_text, paint_compact_status_pills, parse_hex_color, prepare_compact_status_pills,
    resolve_conv_emoji_status,
};
use crate::ui::icons::{self, IconKind};
use crate::ui::motion;
use crate::ui::right_drawer;

const HEADER_HEIGHT: f32 = 64.0;

#[derive(Clone, Copy, PartialEq, Eq, Default)]
enum GroupSortMode {
    #[default]
    NameAsc,
    NameDesc,
    RecentActivity,
}

#[derive(Clone, Copy, PartialEq, Eq, Default)]
enum GroupListFilter {
    #[default]
    All,
    ManagedByMe,
    Community,
}

#[derive(Clone, Copy, PartialEq, Eq, Default)]
enum CloudWorkspaceTab {
    #[default]
    All,
    Media,
    Files,
    Links,
    Voice,
    Notes,
}

#[derive(Clone, Copy, PartialEq, Eq, Default)]
enum TodoStatusSubFilter {
    #[default]
    All,
    Pending,
    Overdue,
    Completed,
}

#[derive(Clone, Copy, PartialEq, Eq, Default)]
enum TodoSortMode {
    #[default]
    Newest,
    EarliestDue,
}

#[derive(Clone, Default)]
struct TodoDraftState {
    title: String,
    description: String,
    assignee_uids: Vec<String>,
    assignee_search: String,
    watcher_uids: Vec<String>,
    watcher_search: String,
    due_days: i32,
    due_date_str: String,
    due_time_str: String,
    error: Option<String>,
}

pub fn draw(ui: &mut egui::Ui, state: &mut AppState, runtime: &RuntimeHandle) {
    let pal = theme::resolve_palette(
        state.theme,
        state.settings.accent_preset,
        state.settings.high_contrast_override,
    );

    let frame_nr = ui.ctx().cumulative_frame_nr();
    let visit_track_id = egui::Id::unique("contacts_visit_frame");
    let last_visit_frame = ui
        .ctx()
        .data(|d| d.get_temp::<u64>(visit_track_id).unwrap_or(0));
    let reentered_view = last_visit_frame == 0 || frame_nr > last_visit_frame.saturating_add(1);
    ui.ctx().data_mut(|d| d.insert_temp(visit_track_id, frame_nr));

    let tab_track_id = egui::Id::unique("contacts_tab_tracker");
    let prev_tab = ui
        .ctx()
        .data(|d| d.get_temp::<Option<ContactsSubTab>>(tab_track_id).flatten());
    let tab_changed = prev_tab != Some(state.contacts_tab);

    let last_read_req_id = egui::Id::unique("contacts_last_read_sync_state");
    let now_ms = Utc::now().timestamp_millis();
    if reentered_view {
        let baseline_ts = state.contact_tab_last_read_ts;
        ui.ctx().data_mut(|d| {
            d.insert_temp(last_read_req_id, Some((baseline_ts, now_ms, false)));
        });
        runtime.send(UiCommand::LoadContactTabLastRead);
    }

    if state.contacts_tab == ContactsSubTab::Requests {
        if let Some((baseline_ts, sent_ms, marked)) = ui
            .ctx()
            .data(|d| d.get_temp::<Option<(i64, i64, bool)>>(last_read_req_id).flatten())
        {
            if !marked {
                let captured = state.contact_tab_last_read_ts != baseline_ts
                    || (state.contact_tab_last_read_ts > 0
                        && now_ms.saturating_sub(sent_ms) >= 1_200)
                    || now_ms.saturating_sub(sent_ms) >= 2_000;
                if captured {
                    ui.ctx().data_mut(|d| {
                        d.insert_temp(last_read_req_id, Some((baseline_ts, sent_ms, true)));
                    });
                    runtime.send(UiCommand::MarkContactTabRead);
                } else {
                    ui.ctx()
                        .request_repaint_after(std::time::Duration::from_millis(400));
                }
            } else if tab_changed {
                runtime.send(UiCommand::MarkContactTabRead);
            }
        } else if tab_changed {
            runtime.send(UiCommand::MarkContactTabRead);
        }
    }

    if (tab_changed || reentered_view)
        && state.contacts_tab == ContactsSubTab::Requests
        && !state.friend_requests_loading
    {
        state.friend_requests_loading = true;
        runtime.send(UiCommand::LoadFriendRequests);
    }

    if let Some(ref lid) = state.contacts_label_filter
        && !state.labels.iter().any(|l| &l.id == lid)
    {
        state.contacts_label_filter = None;
    }

    let sidebar_w = (ui.ctx().content_rect().width() * 0.28).clamp(220.0, 300.0);
    egui::Panel::left("contacts_sidebar")
        .resizable(false)
        .exact_size(sidebar_w)
        .show_separator_line(false)
        .frame(
            Frame::new()
                .fill(pal.sidebar_bg)
                .inner_margin(Margin::same(0)),
        )
        .show(ui, |ui| {
            let panel_rect = ui.max_rect();
            ui.spacing_mut().item_spacing = Vec2::ZERO;

            draw_sidebar_header(ui, state, &pal);
            draw_sidebar_nav(ui, state, runtime, &pal);

            ui.painter().vline(
                panel_rect.right() - 0.5,
                panel_rect.y_range(),
                Stroke::new(1.0, pal.divider),
            );
        });

    ui.ctx()
        .data_mut(|d| d.insert_temp(tab_track_id, Some(state.contacts_tab)));

    let sort_desc_id = ui.make_persistent_id("contacts_sort_desc");
    let mut sort_desc = ui
        .ctx()
        .data(|d| d.get_temp::<bool>(sort_desc_id).unwrap_or(false));
    let grp_sort_id = ui.make_persistent_id("contacts_group_sort_mode");
    let mut group_sort = ui
        .ctx()
        .data(|d| d.get_temp::<GroupSortMode>(grp_sort_id).unwrap_or_default());

    if state.contacts_tab == ContactsSubTab::GroupInvites {
        let invites_fetched_id = ui.make_persistent_id("group_invites_auto_loaded");
        let already_loaded = ui
            .ctx()
            .data(|d| d.get_temp::<bool>(invites_fetched_id).unwrap_or(false));
        if !already_loaded {
            ui.ctx().data_mut(|d| {
                d.insert_temp(invites_fetched_id, true);
                d.insert_temp(egui::Id::unique("group_invites_next_page"), 2usize);
            });
            runtime.send(UiCommand::LoadGroupInvitations);
        }
    }

    egui::CentralPanel::default()
        .frame(Frame::new().fill(pal.chat_bg))
        .show(ui, |ui| {
            ui.spacing_mut().item_spacing = Vec2::ZERO;
            draw_detail_header(ui, state, runtime, &pal, &mut sort_desc, &mut group_sort);
            ui.ctx().data_mut(|d| {
                d.insert_temp(sort_desc_id, sort_desc);
                d.insert_temp(grp_sort_id, group_sort);
            });

            let detail_t = motion::enter_t(
                ui.ctx(),
                egui::Id::unique("contacts_detail_pane_enter"),
                state.contacts_tab as u64,
                0.14,
            );
            if detail_t < 0.999 {
                ui.multiply_opacity(0.4 + 0.6 * detail_t);
            }

            if state.contacts_tab == ContactsSubTab::Friends {
                let body_rect = ui.available_rect_before_wrap();
                let rail_w = 24.0;
                let scroll_w = (body_rect.width() - rail_w - 4.0).max(160.0);
                let scroll_rect =
                    Rect::from_min_size(body_rect.min, Vec2::new(scroll_w, body_rect.height()));
                let rail_rect = Rect::from_min_max(
                    Pos2::new(body_rect.right() - rail_w - 4.0, body_rect.top() + 8.0),
                    Pos2::new(body_rect.right() - 4.0, body_rect.bottom() - 8.0),
                );
                ui.allocate_exact_size(body_rect.size(), Sense::hover());

                let mut scroll_ui = ui.new_child(
                    UiBuilder::new()
                        .max_rect(scroll_rect)
                        .layout(Layout::top_down(Align::LEFT)),
                );
                ScrollArea::vertical()
                    .id_salt("contacts_scroll")
                    .auto_shrink([false, false])
                    .show(&mut scroll_ui, |ui| {
                        ui.spacing_mut().item_spacing = egui::vec2(8.0, 6.0);
                        Frame::new()
                            .inner_margin(Margin::symmetric(20, 16))
                            .show(ui, |ui| {
                                draw_friends_tab(ui, state, runtime, &pal, sort_desc);
                            });
                    });

                draw_friends_az_rail(ui, &pal, rail_rect);
            } else {
                ScrollArea::vertical()
                    .id_salt("contacts_scroll")
                    .auto_shrink([false, false])
                    .show(ui, |ui| {
                        ui.spacing_mut().item_spacing = egui::vec2(8.0, 6.0);
                        Frame::new()
                            .inner_margin(Margin::symmetric(24, 16))
                            .show(ui, |ui| match state.contacts_tab {
                                ContactsSubTab::Friends => {}
                                ContactsSubTab::Groups => {
                                    draw_groups_tab(ui, state, runtime, &pal, group_sort)
                                }
                                ContactsSubTab::Requests => {
                                    draw_requests_tab(ui, state, runtime, &pal)
                                }
                                ContactsSubTab::GroupInvites => {
                                    draw_group_invites_tab(ui, state, runtime, &pal)
                                }
                                ContactsSubTab::OfficialAccounts => {
                                    draw_official_accounts_tab(ui, state, runtime, &pal)
                                }
                            });
                    });
            }
        });
}

fn draw_sidebar_header(ui: &mut egui::Ui, state: &mut AppState, pal: &ZaloPalette) {
    let lang = state.settings.ui_language.clone();
    let avail_w = ui.available_width();
    let (header_rect, _) = ui.allocate_exact_size(Vec2::new(avail_w, HEADER_HEIGHT), Sense::hover());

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

        let inner_rect = header_rect.shrink2(Vec2::new(12.0, 16.0));
        let mut hdr_ui = ui.new_child(
            UiBuilder::new()
                .max_rect(inner_rect)
                .layout(Layout::right_to_left(Align::Center)),
        );
        hdr_ui.spacing_mut().item_spacing.x = 6.0;

        let create_group_tip = tr(&lang, "Tạo nhóm");
        let create_group_resp = icons::icon_button(
            &mut hdr_ui,
            Vec2::splat(32.0),
            17.0,
            IconKind::GroupPlus,
            pal.text_secondary,
            Color32::TRANSPARENT,
            pal.hover_bg,
            pal.selected_bg,
            false,
            8.0,
            create_group_tip,
        );
        create_group_resp.widget_info(|| {
            egui::WidgetInfo::labeled(egui::Role::Button, true, create_group_tip)
        });
        if create_group_resp.clicked() {
            state.modal = ModalKind::CreateGroup {
                name: String::new(),
                search: String::new(),
                selected_uids: HashSet::new(),
                avatar_path: None,
                error: None,
            };
        }

        let add_friend_tip = tr(&lang, "Thêm bạn");
        let add_friend_resp = icons::icon_button(
            &mut hdr_ui,
            Vec2::splat(32.0),
            17.0,
            IconKind::UserPlus,
            pal.text_secondary,
            Color32::TRANSPARENT,
            pal.hover_bg,
            pal.selected_bg,
            false,
            8.0,
            add_friend_tip,
        );
        add_friend_resp.widget_info(|| {
            egui::WidgetInfo::labeled(egui::Role::Button, true, add_friend_tip)
        });
        if add_friend_resp.clicked() {
            open_add_friend_modal(state);
        }

        let search_w = hdr_ui.available_width().max(80.0);
        let (pill_rect, _) =
            hdr_ui.allocate_exact_size(Vec2::new(search_w, 32.0), Sense::hover());
        hdr_ui.painter().rect(
            pill_rect,
            CornerRadius::same(16),
            pal.input_bg,
            Stroke::new(1.0, pal.border),
            StrokeKind::Inside,
        );

        let pill_inner = pill_rect.shrink2(Vec2::new(10.0, 0.0));
        let mut pill_ui = hdr_ui.new_child(
            UiBuilder::new()
                .max_rect(pill_inner)
                .layout(Layout::left_to_right(Align::Center)),
        );
        pill_ui.spacing_mut().item_spacing.x = 6.0;

        let (icon_rect, _) = pill_ui.allocate_exact_size(Vec2::splat(16.0), Sense::hover());
        icons::paint_icon(
            pill_ui.painter(),
            icon_rect.center(),
            14.0,
            IconKind::Search,
            pal.text_muted,
        );

        let has_query = !state.contacts_search.is_empty();
        let clear_reserve = if has_query { 26.0 } else { 0.0 };
        let edit_w = (pill_ui.available_width() - clear_reserve).max(40.0);
        pill_ui.add_sized(
            Vec2::new(edit_w, 24.0),
            TextEdit::singleline(&mut state.contacts_search)
                .frame(Frame::new())
                .hint_text(tr(&lang, "Tìm kiếm"))
                .margin(Margin::ZERO),
        );

        if has_query
            && icons::icon_button(
                &mut pill_ui,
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
            state.contacts_search.clear();
        }
    }
}

fn draw_sidebar_nav(
    ui: &mut egui::Ui,
    state: &mut AppState,
    runtime: &RuntimeHandle,
    pal: &ZaloPalette,
) {
    let lang = state.settings.ui_language.clone();
    let friends_count = state
        .users
        .values()
        .filter(|u| u.is_friend && u.uid != state.self_uid)
        .count();
    let groups_count = state.groups.len();
    let requests_count = total_incoming_requests_count(state);
    let group_invites_count = state.group_invitations.len();
    let oa_count = collect_oa_entries(state).len();

    ui.add_space(6.0);

    let items = [
        (
            ContactsSubTab::Friends,
            IconKind::Contacts,
            format!("{} ({friends_count})", tr(&lang, "Danh sách bạn bè")),
            0usize,
        ),
        (
            ContactsSubTab::Groups,
            IconKind::GroupPlus,
            format!(
                "{} ({groups_count})",
                tr(&lang, "Danh sách nhóm và cộng đồng")
            ),
            0usize,
        ),
        (
            ContactsSubTab::Requests,
            IconKind::UserPlus,
            tr(&lang, "Lời mời kết bạn").to_string(),
            requests_count,
        ),
        (
            ContactsSubTab::GroupInvites,
            IconKind::Invite,
            tr(&lang, "Lời mời vào nhóm").to_string(),
            group_invites_count,
        ),
        (
            ContactsSubTab::OfficialAccounts,
            IconKind::Shield,
            format!("{} ({oa_count})", tr(&lang, "Official Account")),
            0usize,
        ),
    ];

    let mut first_top: Option<f32> = None;
    let mut active_rect: Option<Rect> = None;
    for (tab, icon, label, badge_count) in items {
        let active = state.contacts_tab == tab;
        let item_resp = draw_sidebar_nav_item(ui, pal, icon, &label, active, badge_count);
        if first_top.is_none() {
            first_top = Some(item_resp.rect.top());
        }
        if active {
            active_rect = Some(item_resp.rect);
        }
        if item_resp.clicked() {
            let switched = state.contacts_tab != tab;
            state.contacts_tab = tab;
            if tab == ContactsSubTab::GroupInvites {
                ui.ctx().data_mut(|d| {
                    d.insert_temp(egui::Id::unique("group_invites_next_page"), 2usize);
                });
                runtime.send(UiCommand::LoadGroupInvitations);
            } else if tab == ContactsSubTab::Requests && switched && !state.friend_requests_loading
            {
                state.friend_requests_loading = true;
                runtime.send(UiCommand::LoadFriendRequests);
            }
        }
    }
    if let (Some(base_top), Some(target_rect)) = (first_top, active_rect) {
        let rel_y = target_rect.center().y - base_top;
        let slid_rel_y = motion::slide_f32(
            ui.ctx(),
            egui::Id::unique("contacts_sidebar_tab_pill_y"),
            rel_y,
            motion::DUR_TAB_SLIDE,
        );
        let pill_h = 22.0_f32.min((target_rect.height() - 12.0).max(12.0));
        let pill_rect = Rect::from_min_size(
            Pos2::new(target_rect.left() + 2.0, base_top + slid_rel_y - pill_h * 0.5),
            Vec2::new(3.0, pill_h),
        );
        if ui.is_rect_visible(pill_rect) {
            ui.painter()
                .rect_filled(pill_rect, CornerRadius::same(2), pal.accent_blue);
        }
    }
}

fn draw_sidebar_nav_item(
    ui: &mut egui::Ui,
    pal: &ZaloPalette,
    icon: IconKind,
    label: &str,
    active: bool,
    badge_count: usize,
) -> egui::Response {
    let avail_w = ui.available_width();
    let (rect, resp) = ui.allocate_exact_size(Vec2::new(avail_w, 48.0), Sense::click());

    if ui.is_rect_visible(rect) {
        let hov = motion::hover_t(ui.ctx(), resp.id, resp.hovered());
        let prs = motion::press_t(ui.ctx(), resp.id, resp.is_pointer_button_down_on());
        let act = motion::bool_t(
            ui.ctx(),
            resp.id.with("m_act"),
            active,
            motion::DUR_HOVER,
            motion::ease_out_cubic,
        );
        let rest_bg = motion::lerp_color(Color32::TRANSPARENT, pal.hover_bg, hov);
        let mut bg = motion::lerp_color(rest_bg, pal.selected_bg, act);
        if prs > 0.005 {
            let overlay = if pal.sidebar_bg.r() < 128 {
                Color32::WHITE
            } else {
                Color32::BLACK
            };
            bg = motion::lerp_color(bg, overlay.gamma_multiply(0.14), prs * 0.45);
        }
        let paint_rect = if prs > 0.005 {
            motion::scale_rect_center(rect, 1.0 - prs * 0.018)
        } else {
            rect
        };
        let row_radius = if prs > 0.005 {
            CornerRadius::from((prs * 4.0).round() as u8)
        } else {
            CornerRadius::ZERO
        };
        if bg != Color32::TRANSPARENT {
            ui.painter().rect_filled(paint_rect, row_radius, bg);
        }
        motion::paint_click_ripple(ui, &resp, rect, 6.0, pal.accent_blue);

        let inner = rect.shrink2(Vec2::new(16.0, 0.0));
        let mut row_ui = ui.new_child(
            UiBuilder::new()
                .max_rect(inner)
                .layout(Layout::left_to_right(Align::Center)),
        );
        row_ui.spacing_mut().item_spacing.x = 12.0;

        let (icon_rect, _) = row_ui.allocate_exact_size(Vec2::splat(20.0), Sense::hover());
        let icon_color = motion::lerp_color(pal.text_secondary, pal.accent_blue, act);
        icons::paint_icon(row_ui.painter(), icon_rect.center(), 18.0, icon, icon_color);

        let badge_reserve = if badge_count > 0 { 32.0 } else { 0.0 };
        let text_w = (row_ui.available_width() - badge_reserve).max(40.0);
        row_ui.allocate_ui_with_layout(
            Vec2::new(text_w, 48.0),
            Layout::left_to_right(Align::Center),
            |ui| {
                let text = if active {
                    theme::semibold(label, 14.0, pal.text_primary)
                } else {
                    RichText::new(label).size(theme::scaled_size(14.0)).color(pal.text_primary)
                };
                ui.add(Label::new(text).selectable(false).truncate());
            },
        );

        if badge_count > 0 {
            row_ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                let badge_pos = Pos2::new(inner.right(), rect.center().y);
                avatar::draw_badge_count(ui, badge_pos, badge_count as i32, pal.unread_red);
            });
        }
    }

    resp.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Button, true, label));
    resp.on_hover_cursor(CursorIcon::PointingHand)
}

fn draw_friends_az_rail(ui: &mut egui::Ui, pal: &ZaloPalette, rail_rect: Rect) {
    if rail_rect.height() < 120.0 {
        return;
    }
    let active_id = egui::Id::unique("contacts_active_sections");
    let jump_id = egui::Id::unique("contacts_jump_section");
    let active_sections = ui
        .ctx()
        .data(|d| d.get_temp::<HashSet<char>>(active_id).unwrap_or_default());
    if active_sections.is_empty() {
        return;
    }

    let letters: [char; 27] = [
        'A', 'B', 'C', 'D', 'E', 'F', 'G', 'H', 'I', 'J', 'K', 'L', 'M', 'N', 'O', 'P', 'Q', 'R',
        'S', 'T', 'U', 'V', 'W', 'X', 'Y', 'Z', '#',
    ];
    let step_h = (rail_rect.height() / letters.len() as f32).clamp(10.0, 20.0);
    let total_h = step_h * letters.len() as f32;
    let start_y = (rail_rect.center().y - total_h * 0.5).max(rail_rect.top());

    for (idx, ch) in letters.iter().enumerate() {
        let cell_rect = Rect::from_min_size(
            Pos2::new(rail_rect.left(), start_y + idx as f32 * step_h),
            Vec2::new(rail_rect.width(), step_h),
        );
        let has_section = active_sections.contains(ch);
        let resp = ui.interact(
            cell_rect,
            ui.make_persistent_id(("az_rail", *ch)),
            if has_section {
                Sense::click()
            } else {
                Sense::hover()
            },
        );
        let hovered = has_section && resp.hovered();
        if hovered {
            ui.painter().circle_filled(
                cell_rect.center(),
                (step_h * 0.46).min(10.0),
                pal.selected_bg,
            );
        }
        let color = if hovered {
            pal.accent_blue
        } else if has_section {
            pal.text_secondary
        } else {
            pal.text_muted.gamma_multiply(0.45)
        };
        let font_sz = theme::scaled_size((step_h * 0.65).clamp(8.5, 11.0));
        ui.painter().text(
            cell_rect.center(),
            Align2::CENTER_CENTER,
            ch.to_string(),
            FontId::proportional(font_sz),
            color,
        );
        if has_section && resp.on_hover_cursor(CursorIcon::PointingHand).clicked() {
            ui.ctx().data_mut(|d| d.insert_temp(jump_id, Some(*ch)));
            ui.ctx().request_repaint();
        }
    }
}

fn draw_detail_header_actions(
    ui: &mut egui::Ui,
    state: &mut AppState,
    runtime: &RuntimeHandle,
    pal: &ZaloPalette,
    sort_desc: &mut bool,
    group_sort: &mut GroupSortMode,
) {
    let lang = state.settings.ui_language.clone();
    match state.contacts_tab {
        ContactsSubTab::Friends => {
            let sort_label = if *sort_desc {
                tr(&lang, "Sắp xếp: Tên Z-A")
            } else {
                tr(&lang, "Sắp xếp: Tên A-Z")
            };
            let sort_resp = right_drawer::dropdown_button(
                ui,
                pal,
                sort_label,
                false,
                Vec2::new(136.0, 30.0),
                theme::scaled_size(12.5),
                8.0,
            );
            Popup::menu(&sort_resp).width(156.0).show(|ui| {
                if right_drawer::menu_check_row(ui, pal, tr(&lang, "Tên A-Z"), !*sort_desc)
                    .clicked()
                {
                    *sort_desc = false;
                    ui.close();
                }
                if right_drawer::menu_check_row(ui, pal, tr(&lang, "Tên Z-A"), *sort_desc).clicked()
                {
                    *sort_desc = true;
                    ui.close();
                }
            });

            if secondary_button(ui, pal, tr(&lang, "Lịch hẹn")).clicked() {
                state.modal = ModalKind::CalendarModal;
            }
        }
        ContactsSubTab::Groups => {
            let sort_label = match *group_sort {
                GroupSortMode::NameAsc => tr(&lang, "Sắp xếp: Tên A-Z"),
                GroupSortMode::NameDesc => tr(&lang, "Sắp xếp: Tên Z-A"),
                GroupSortMode::RecentActivity => tr(&lang, "Sắp xếp: Hoạt động gần đây"),
            };
            let sort_resp = right_drawer::dropdown_button(
                ui,
                pal,
                sort_label,
                false,
                Vec2::new(150.0, 30.0),
                theme::scaled_size(12.5),
                8.0,
            );
            Popup::menu(&sort_resp).width(204.0).show(|ui| {
                for (mode, lbl) in [
                    (GroupSortMode::NameAsc, tr(&lang, "Tên A-Z")),
                    (GroupSortMode::NameDesc, tr(&lang, "Tên Z-A")),
                    (
                        GroupSortMode::RecentActivity,
                        tr(&lang, "Hoạt động gần đây"),
                    ),
                ] {
                    if right_drawer::menu_check_row(ui, pal, lbl, *group_sort == mode).clicked() {
                        *group_sort = mode;
                        ui.close();
                    }
                }
            });

            if secondary_button(ui, pal, tr(&lang, "Tham gia nhóm bằng link")).clicked() {
                state.modal = ModalKind::JoinGroupByLink {
                    link_input: String::new(),
                    loading: false,
                    preview: None,
                    error: None,
                };
            }
        }
        ContactsSubTab::Requests => {
            if secondary_button(ui, pal, tr(&lang, "Mời kết bạn")).clicked() {
                open_add_friend_modal(state);
            }
            let refresh_label = tr(&lang, "Làm mới");
            let refresh_resp = theme::action_button(
                ui,
                !state.friend_requests_loading,
                Button::new(
                    RichText::new(refresh_label)
                        .size(theme::scaled_size(13.0))
                        .color(if state.friend_requests_loading {
                            pal.text_muted
                        } else {
                            pal.text_primary
                        }),
                )
                .fill(pal.input_bg)
                .stroke(Stroke::new(1.0, pal.border))
                .corner_radius(CornerRadius::same(8))
                .min_size(Vec2::new(82.0, 30.0)),
            );
            refresh_resp.widget_info(|| {
                egui::WidgetInfo::labeled(
                    egui::Role::Button,
                    !state.friend_requests_loading,
                    refresh_label,
                )
            });
            if refresh_resp.clicked() {
                state.friend_requests_loading = true;
                runtime.send(UiCommand::LoadFriendRequests);
            }
            if state.friend_requests_loading {
                ui.spinner();
            }
        }
        ContactsSubTab::GroupInvites => {
            if secondary_button(ui, pal, tr(&lang, "Làm mới")).clicked() {
                runtime.send(UiCommand::LoadGroupInvitations);
            }
            if secondary_button(ui, pal, tr(&lang, "Tham gia bằng link")).clicked() {
                state.modal = ModalKind::JoinGroupByLink {
                    link_input: String::new(),
                    loading: false,
                    preview: None,
                    error: None,
                };
            }
        }
        ContactsSubTab::OfficialAccounts => {}
    }
}

fn draw_detail_header(
    ui: &mut egui::Ui,
    state: &mut AppState,
    runtime: &RuntimeHandle,
    pal: &ZaloPalette,
    sort_desc: &mut bool,
    group_sort: &mut GroupSortMode,
) {
    let lang = state.settings.ui_language.clone();
    let avail_w = ui.available_width();
    let query = fold_vietnamese(state.contacts_search.trim());
    let (icon, title) = match state.contacts_tab {
        ContactsSubTab::Friends => {
            let count = state
                .users
                .values()
                .filter(|u| {
                    u.is_friend
                        && u.uid != state.self_uid
                        && user_matches_query(u, &query)
                        && friend_matches_selected_label(state, &u.uid)
                })
                .count();
            (
                IconKind::Contacts,
                format!("{} ({count})", tr(&lang, "Danh sách bạn bè")),
            )
        }
        ContactsSubTab::Groups => {
            let grp_filter = ui.ctx().data(|d| {
                d.get_temp::<GroupListFilter>(egui::Id::unique("contacts_group_filter"))
                    .unwrap_or_default()
            });
            let count = state
                .groups
                .values()
                .filter(|g| {
                    group_matches_query(g, &query)
                        && group_matches_list_filter(state, g, grp_filter)
                })
                .count();
            (
                IconKind::GroupPlus,
                format!("{} ({count})", tr(&lang, "Danh sách nhóm và cộng đồng")),
            )
        }
        ContactsSubTab::Requests => {
            let in_count = merged_incoming_requests(state)
                .iter()
                .filter(|r| request_matches_query(state, r, &query))
                .count();
            let sent_count = state
                .sent_requests
                .iter()
                .filter(|r| sent_request_matches_query(state, r, &query))
                .count();
            (
                IconKind::UserPlus,
                format!(
                    "{} ({})",
                    tr(&lang, "Lời mời kết bạn"),
                    in_count + sent_count
                ),
            )
        }
        ContactsSubTab::GroupInvites => {
            let count = state
                .group_invitations
                .iter()
                .filter(|inv| {
                    query.is_empty()
                        || fold_vietnamese(&inv.name).contains(&query)
                        || fold_vietnamese(&inv.desc).contains(&query)
                })
                .count();
            (
                IconKind::Invite,
                format!("{} ({count})", tr(&lang, "Lời mời vào nhóm")),
            )
        }
        ContactsSubTab::OfficialAccounts => {
            let count = collect_oa_entries(state)
                .into_iter()
                .filter(|e| {
                    query.is_empty()
                        || fold_vietnamese(&e.name).contains(&query)
                        || fold_vietnamese(&e.uid).contains(&query)
                })
                .count();
            (
                IconKind::Shield,
                format!("{} ({count})", tr(&lang, "Official Account")),
            )
        }
    };

    if avail_w < 580.0 {
        let resp = Frame::new()
            .fill(if theme::is_glass_theme(state.theme) {
                Color32::TRANSPARENT
            } else {
                pal.header_bg
            })
            .inner_margin(Margin::symmetric(16, 10))
            .show(ui, |ui| {
                ui.set_width((avail_w - 32.0).max(120.0));
                ui.horizontal(|ui| {
                    ui.spacing_mut().item_spacing.x = 10.0;
                    let (icon_rect, _) = ui.allocate_exact_size(Vec2::splat(22.0), Sense::hover());
                    icons::paint_icon(
                        ui.painter(),
                        icon_rect.center(),
                        19.0,
                        icon,
                        pal.text_primary,
                    );
                    ui.add(
                        Label::new(theme::semibold(&title, 16.0, pal.text_primary))
                            .selectable(false)
                            .truncate(),
                    );
                });
                ui.add_space(6.0);
                ui.horizontal_wrapped(|ui| {
                    ui.spacing_mut().item_spacing = egui::vec2(8.0, 6.0);
                    draw_detail_header_actions(ui, state, runtime, pal, sort_desc, group_sort);
                });
            });
        let r = resp.response.rect;
        ui.painter()
            .hline(r.x_range(), r.bottom() - 0.5, Stroke::new(1.0, pal.divider));
        return;
    }

    let (header_rect, _) = ui.allocate_exact_size(Vec2::new(avail_w, HEADER_HEIGHT), Sense::hover());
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

        let inner = header_rect.shrink2(Vec2::new(20.0, 0.0));
        let mut hdr_ui = ui.new_child(
            UiBuilder::new()
                .max_rect(inner)
                .layout(Layout::right_to_left(Align::Center)),
        );
        hdr_ui.spacing_mut().item_spacing.x = 10.0;
        draw_detail_header_actions(&mut hdr_ui, state, runtime, pal, sort_desc, group_sort);

        let left_w = hdr_ui.available_width().max(80.0);
        hdr_ui.allocate_ui_with_layout(
            Vec2::new(left_w, HEADER_HEIGHT),
            Layout::left_to_right(Align::Center),
            |ui| {
                ui.spacing_mut().item_spacing.x = 10.0;
                let (icon_rect, _) = ui.allocate_exact_size(Vec2::splat(22.0), Sense::hover());
                icons::paint_icon(
                    ui.painter(),
                    icon_rect.center(),
                    19.0,
                    icon,
                    pal.text_primary,
                );

                ui.add(
                    Label::new(theme::semibold(title, 16.0, pal.text_primary))
                        .selectable(false)
                        .truncate(),
                );
            },
        );
    }
}

fn friend_label_ids(state: &AppState, uid: &str) -> Vec<String> {
    let mut ids: Vec<String> = state
        .conversations
        .iter()
        .find(|c| c.thread_id == uid && c.thread_type == thread_type::USER)
        .map(AppState::conversation_label_ids)
        .unwrap_or_default();
    let u_prefixed = format!("u{uid}");
    let z_prefixed = format!("0_{uid}");
    for lbl in &state.labels {
        let in_label = lbl.conversations.iter().any(|cid| {
            let trimmed = cid.trim();
            trimmed == uid || trimmed == u_prefixed || trimmed == z_prefixed
        });
        if in_label && !ids.iter().any(|id| id == &lbl.id) {
            ids.push(lbl.id.clone());
        }
    }
    ids
}

fn friend_matches_selected_label(state: &AppState, uid: &str) -> bool {
    let Some(lid) = state.contacts_label_filter.as_deref() else {
        return true;
    };
    if !state.labels.iter().any(|l| l.id == lid) {
        return true;
    }
    friend_label_ids(state, uid).iter().any(|id| id == lid)
}

fn draw_friends_tab(
    ui: &mut egui::Ui,
    state: &mut AppState,
    runtime: &RuntimeHandle,
    pal: &ZaloPalette,
    sort_desc: bool,
) {
    if let Some(ref lid) = state.contacts_label_filter
        && !state.labels.iter().any(|l| &l.id == lid)
    {
        state.contacts_label_filter = None;
    }
    let lang = state.settings.ui_language.clone();
    let now_ms = Utc::now().timestamp_millis();
    let online_cnt = state
        .users
        .values()
        .filter(|u| u.is_friend && u.uid != state.self_uid && state.is_user_online(&u.uid, now_ms))
        .count();

    ui.horizontal_wrapped(|ui| {
        ui.spacing_mut().item_spacing = egui::vec2(6.0, 6.0);
        let all_selected = state.contacts_label_filter.is_none() && !state.contacts_online_only;
        if filter_chip(ui, pal, tr(&lang, "Tất cả"), None, all_selected).clicked() {
            state.contacts_label_filter = None;
            state.contacts_online_only = false;
        }
        let online_label = format!("{} ({online_cnt})", tr(&lang, "Đang hoạt động"));
        if filter_chip(
            ui,
            pal,
            &online_label,
            Some(pal.online_green),
            state.contacts_online_only,
        )
        .clicked()
        {
            state.contacts_online_only = !state.contacts_online_only;
        }
        if !state.labels.is_empty() {
            let labels = state.labels.clone();
            for lbl in &labels {
                let selected = state.contacts_label_filter.as_deref() == Some(lbl.id.as_str());
                let swatch = parse_hex_color(&lbl.color, pal.accent_blue);
                if filter_chip(ui, pal, &label_display_text(lbl), Some(swatch), selected).clicked()
                {
                    state.contacts_label_filter = if selected {
                        None
                    } else {
                        Some(lbl.id.clone())
                    };
                }
            }
        }
        let manage_lbl = tr(&lang, "+ Quản lý nhãn");
        let manage_resp = ui
            .add(
                Button::new(
                    RichText::new(manage_lbl)
                        .size(theme::scaled_size(12.0))
                        .color(pal.accent_blue),
                )
                .fill(Color32::TRANSPARENT)
                .stroke(Stroke::new(1.0, pal.border))
                .corner_radius(CornerRadius::same(14)),
            )
            .on_hover_cursor(CursorIcon::PointingHand);
        manage_resp.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Button, true, manage_lbl));
        if manage_resp.clicked() {
            state.modal = ModalKind::LabelManager {
                editing_id: None,
                name_input: String::new(),
                emoji_input: String::new(),
                color_idx: 0,
            };
        }
    });
    ui.add_space(10.0);

    let query = fold_vietnamese(state.contacts_search.trim());
    let mut friends: Vec<DbUser> = state
        .users
        .values()
        .filter(|u| {
            u.is_friend
                && u.uid != state.self_uid
                && user_matches_query(u, &query)
                && friend_matches_selected_label(state, &u.uid)
                && (!state.contacts_online_only || state.is_user_online(&u.uid, now_ms))
        })
        .cloned()
        .collect();

    if sort_desc {
        friends.sort_by_cached_key(|u| {
            let label = best_user_label(u);
            let k = friend_section_key(label);
            (
                k == '#',
                std::cmp::Reverse((k, vietnamese_sort_key(label), u.uid.clone())),
            )
        });
    } else {
        friends.sort_by_cached_key(|u| {
            let label = best_user_label(u);
            let k = friend_section_key(label);
            (k == '#', k, vietnamese_sort_key(label), u.uid.clone())
        });
    }

    let active_sections: HashSet<char> = friends
        .iter()
        .map(|f| {
            let label = state.user_display_label(&f.uid, best_user_label(f));
            friend_section_key(&label)
        })
        .collect();
    ui.ctx().data_mut(|d| {
        d.insert_temp(
            egui::Id::unique("contacts_active_sections"),
            active_sections,
        );
    });

    if friends.is_empty() {
        empty_state(
            ui,
            pal,
            if query.is_empty()
                && state.contacts_label_filter.is_none()
                && !state.contacts_online_only
            {
                tr(&lang, "Chưa có bạn bè nào")
            } else {
                tr(&lang, "Không tìm thấy bạn bè phù hợp")
            },
        );
        return;
    }

    let jump_id = egui::Id::unique("contacts_jump_section");
    let jump_target = ui
        .ctx()
        .data(|d| d.get_temp::<Option<char>>(jump_id).flatten());
    let mut jumped = false;

    let mut current_section: Option<char> = None;
    for friend in &friends {
        let label = state.user_display_label(&friend.uid, best_user_label(friend));
        let section = friend_section_key(&label);
        if current_section != Some(section) {
            if current_section.is_some() {
                ui.add_space(10.0);
            }
            let sec_resp = ui.push_id(("friend_section", section), |ui| {
                ui.label(theme::semibold(section.to_string(), 14.5, pal.text_secondary))
            });
            if jump_target == Some(section) {
                ui.scroll_to_rect(sec_resp.response.rect, Some(Align::TOP));
                jumped = true;
            }
            ui.add_space(4.0);
            current_section = Some(section);
        }

        ui.push_id(&friend.uid, |ui| {
            draw_friend_card(ui, state, runtime, pal, friend, &label, now_ms);
            ui.add_space(6.0);
        });
    }
    if jumped || jump_target.is_some() {
        ui.ctx()
            .data_mut(|d| d.insert_temp::<Option<char>>(jump_id, None));
    }
}

fn paint_star_badge(painter: &egui::Painter, center: Pos2, outer_r: f32, color: Color32) {
    let inner_r = outer_r * 0.44;
    let mut pts = Vec::with_capacity(10);
    for i in 0..10 {
        let angle = -std::f32::consts::FRAC_PI_2 + i as f32 * std::f32::consts::PI / 5.0;
        let r = if i % 2 == 0 { outer_r } else { inner_r };
        pts.push(Pos2::new(center.x + r * angle.cos(), center.y + r * angle.sin()));
    }
    painter.add(Shape::convex_polygon(pts, color, Stroke::NONE));
}

fn filter_chip(
    ui: &mut egui::Ui,
    pal: &ZaloPalette,
    text: &str,
    swatch: Option<Color32>,
    selected: bool,
) -> egui::Response {
    let fg = if selected {
        swatch.unwrap_or(pal.accent_blue)
    } else if let Some(dot) = swatch {
        dot
    } else {
        pal.text_secondary
    };
    let font = if selected {
        FontId::new(
            theme::scaled_size(12.0),
            egui::FontFamily::Name(theme::FONT_SEMIBOLD.into()),
        )
    } else {
        FontId::proportional(theme::scaled_size(12.0))
    };
    let galley = ui.painter().layout_no_wrap(text.to_string(), font, fg);
    let dot_space = if swatch.is_some() { 14.0 } else { 0.0 };
    let w = (galley.size().x + dot_space + 20.0).max(48.0);
    let h = 26.0_f32;
    let (rect, resp) = ui.allocate_exact_size(Vec2::new(w, h), Sense::click());
    if ui.is_rect_visible(rect) {
        let hov = motion::hover_t(ui.ctx(), resp.id, resp.hovered());
        let prs = motion::press_t(ui.ctx(), resp.id, resp.is_pointer_button_down_on());
        let act = motion::bool_t(
            ui.ctx(),
            resp.id.with("m_act"),
            selected,
            motion::DUR_HOVER,
            motion::ease_out_cubic,
        );
        let base_fill = motion::lerp_color(pal.card_bg, pal.hover_bg, hov);
        let fill = motion::lerp_color(base_fill, pal.selected_bg, act);
        let hover_border = motion::lerp_color(pal.border, pal.accent_blue, hov * 0.45);
        let border = motion::lerp_color(hover_border, pal.accent_blue, act);
        let paint_rect = motion::scale_rect_center(rect, 1.0 - prs * 0.04);
        ui.painter().rect(
            paint_rect,
            CornerRadius::same(13),
            fill,
            Stroke::new(1.0, border),
            StrokeKind::Inside,
        );
        motion::paint_click_ripple(ui, &resp, paint_rect, 13.0, pal.accent_blue);
        let mut text_x = paint_rect.left() + 10.0;
        if let Some(dot) = swatch {
            ui.painter().circle_filled(
                Pos2::new(paint_rect.left() + 13.0, paint_rect.center().y),
                4.0,
                dot,
            );
            text_x = paint_rect.left() + 22.0;
        }
        ui.painter().galley(
            Pos2::new(text_x, paint_rect.center().y - galley.size().y * 0.5),
            galley,
            fg,
        );
    }
    resp.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Button, true, text));
    resp.on_hover_cursor(CursorIcon::PointingHand)
}

fn draw_friend_card(
    ui: &mut egui::Ui,
    state: &mut AppState,
    runtime: &RuntimeHandle,
    pal: &ZaloPalette,
    friend: &DbUser,
    name: &str,
    now_ms: i64,
) {
    let lang = state.settings.ui_language.clone();
    let presence = state.resolve_user_presence(&friend.uid, now_ms);
    let is_online = matches!(presence, UserPresenceStatus::Online { .. });
    let presence_info = format_user_presence_label(&presence, &lang);
    let is_close_friend =
        state.close_friend_uids.contains(&friend.uid) || friend.is_close_friend;
    let close_lbl = tr(&lang, "Bạn thân");
    let status_badges: Vec<UserStatusBadge> = state
        .collect_user_status_badges(&friend.uid, false, false, &lang)
        .into_iter()
        .filter(|b| b.label != close_lbl)
        .collect();
    let emoji_status = resolve_conv_emoji_status(state, &friend.uid);
    let emoji_status_tex = emoji_status
        .as_ref()
        .and_then(|(_, url_opt)| url_opt.as_deref())
        .and_then(|url| {
            let key = avatar::image_key_for_url("emoji_status", url);
            avatar::ensure_image_texture(state, runtime, &key, url)
        });

    let real_name = state.resolve_sender_real_name(&friend.uid, &friend.display_name);
    let alias_note = if !friend.alias.trim().is_empty() && friend.alias.trim() != real_name {
        Some(format!("{}: {real_name}", tr(&lang, "Tên Zalo")))
    } else {
        None
    };
    let mut extra_parts: Vec<String> = Vec::new();
    if let Some(note) = alias_note {
        extra_parts.push(note);
        if !friend.phone.trim().is_empty() {
            extra_parts.push(friend.phone.trim().to_string());
        }
    } else {
        if !friend.phone.trim().is_empty() {
            extra_parts.push(friend.phone.trim().to_string());
        }
        if !friend.status.trim().is_empty() {
            extra_parts.push(friend.status.trim().to_string());
        }
    }
    let has_subtitle = presence_info.is_some() || !extra_parts.is_empty();

    let avail_w = ui.available_width();
    let (row_rect, row_resp) = ui.allocate_exact_size(Vec2::new(avail_w, 64.0), Sense::click());
    row_resp.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Button, true, name));

    if ui.is_rect_visible(row_rect) {
        let bg_idx = ui.painter().add(egui::Shape::Noop);
        let inner_rect = row_rect.shrink2(Vec2::new(14.0, 10.0));
        let hovered_est = ui.rect_contains_pointer(row_rect);
        let card_bg = if hovered_est { pal.hover_bg } else { pal.card_bg };

        let mut row_ui = ui.new_child(
            UiBuilder::new()
                .max_rect(inner_rect)
                .layout(Layout::left_to_right(Align::Center)),
        );

        let av_resp = avatar::draw_avatar_on(
            &mut row_ui,
            state,
            runtime,
            pal,
            &friend.avatar,
            name,
            40.0,
            is_online,
            false,
            card_bg,
        )
        .on_hover_cursor(CursorIcon::PointingHand)
        .on_hover_text(tr(&lang, "Xem hồ sơ"));
        let av_clicked = av_resp.clicked();
        let av_hovered = av_resp.hovered();

        row_ui.add_space(12.0);

        let mut msg_clicked = false;
        let mut msg_hovered = false;
        let mut msg_resp_opt: Option<egui::Response> = None;
        let mut more_clicked = false;
        let mut more_hovered = false;
        let more_popup_id = ui.make_persistent_id(("friend_more_menu", &friend.uid));
        let more_open = Popup::is_id_open(ui.ctx(), more_popup_id);

        row_ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
            let more_tip = tr(&lang, "Tùy chọn");
            let more_resp = icons::icon_button(
                ui,
                Vec2::splat(32.0),
                16.0,
                IconKind::MoreHorizontal,
                pal.text_secondary,
                pal.input_bg,
                pal.hover_bg,
                pal.selected_bg,
                more_open,
                8.0,
                more_tip,
            );
            more_resp.widget_info(|| {
                egui::WidgetInfo::labeled(egui::Role::Button, true, format!("{more_tip} — {name}"))
            });
            more_clicked = more_resp.clicked();
            more_hovered = more_resp.hovered();
            Popup::menu(&more_resp)
                .id(more_popup_id)
                .width(204.0)
                .show(|ui| {
                    draw_friend_actions_menu(ui, state, runtime, pal, friend, name);
                });

            ui.add_space(6.0);

            let msg_label = tr(&lang, "Nhắn tin");
            let msg_resp = ui
                .add(
                    Button::new(theme::semibold(msg_label, 13.0, pal.accent_blue))
                        .fill(pal.selected_bg)
                        .stroke(Stroke::NONE)
                        .corner_radius(CornerRadius::same(8))
                        .min_size(Vec2::new(86.0, 32.0)),
                )
                .on_hover_cursor(CursorIcon::PointingHand);
            msg_resp.widget_info(|| {
                egui::WidgetInfo::labeled(egui::Role::Button, true, format!("{msg_label} — {name}"))
            });
            msg_clicked = msg_resp.clicked();
            msg_hovered = msg_resp.hovered();
            msg_resp_opt = Some(msg_resp);

            ui.add_space(8.0);

            let text_w = ui.available_width().max(80.0);
            ui.allocate_ui_with_layout(
                Vec2::new(text_w, 42.0),
                Layout::top_down(Align::LEFT),
                |ui| {
                    ui.spacing_mut().item_spacing.y = 2.0;
                    if !has_subtitle {
                        ui.add_space(10.0);
                    } else {
                        ui.add_space(1.0);
                    }
                    ui.horizontal(|ui| {
                        ui.spacing_mut().item_spacing.x = 5.0;
                        let star_reserve = if is_close_friend { 19.0 } else { 0.0 };
                        let es_reserve = if emoji_status.is_some() { 19.0 } else { 0.0 };
                        let pill_budget = (text_w - star_reserve - es_reserve - 72.0).max(0.0);
                        let (status_pills, badge_reserve) =
                            prepare_compact_status_pills(ui, &status_badges, pill_budget, 5.0, pal);
                        let name_max_w =
                            (text_w - star_reserve - es_reserve - badge_reserve).max(40.0);
                        if is_close_friend {
                            let (star_r, star_resp) =
                                ui.allocate_exact_size(Vec2::splat(14.0), Sense::hover());
                            paint_star_badge(ui.painter(), star_r.center(), 6.0, pal.pin_amber);
                            star_resp.on_hover_text(tr(&lang, "Bạn thân"));
                        }
                        let mut name_job = LayoutJob::single_section(
                            name.to_string(),
                            TextFormat {
                                font_id: FontId::new(
                                    theme::scaled_size(14.5),
                                    FontFamily::Name(theme::FONT_SEMIBOLD.into()),
                                ),
                                color: pal.text_primary,
                                ..Default::default()
                            },
                        );
                        name_job.wrap = egui::text::TextWrapping {
                            max_width: name_max_w,
                            max_rows: 1,
                            break_anywhere: true,
                            overflow_character: Some('…'),
                        };
                        ui.add(Label::new(name_job).selectable(false));
                        if !status_pills.is_empty() {
                            paint_compact_status_pills(ui, status_pills);
                        }
                        if let Some((es_cap, _)) = emoji_status.as_ref() {
                            let side = if emoji_status_tex.is_some() { 14.0 } else { 10.0 };
                            let (es_rect, es_resp) =
                                ui.allocate_exact_size(Vec2::splat(side), Sense::hover());
                            if let Some(tex_id) = emoji_status_tex {
                                egui::Image::new((tex_id, Vec2::splat(side)))
                                    .paint_at(ui, es_rect);
                            } else {
                                ui.painter()
                                    .circle_filled(es_rect.center(), 4.0, pal.accent_blue);
                            }
                            es_resp.on_hover_text(es_cap);
                        }
                    });
                    if has_subtitle {
                        let sub_size = theme::scaled_size(12.5);
                        let mut sub_job = LayoutJob::default();
                        if let Some((p_label, p_is_online)) = presence_info {
                            sub_job.append(
                                &p_label,
                                0.0,
                                TextFormat {
                                    font_id: FontId::proportional(sub_size),
                                    color: if p_is_online {
                                        pal.online_text
                                    } else {
                                        pal.text_secondary
                                    },
                                    ..Default::default()
                                },
                            );
                            if !extra_parts.is_empty() {
                                sub_job.append(
                                    &format!(" · {}", extra_parts.join(" · ")),
                                    0.0,
                                    TextFormat {
                                        font_id: FontId::proportional(sub_size),
                                        color: pal.text_secondary,
                                        ..Default::default()
                                    },
                                );
                            }
                        } else {
                            sub_job.append(
                                &extra_parts.join(" · "),
                                0.0,
                                TextFormat {
                                    font_id: FontId::proportional(sub_size),
                                    color: pal.text_secondary,
                                    ..Default::default()
                                },
                            );
                        }
                        sub_job.wrap = egui::text::TextWrapping {
                            max_width: text_w,
                            max_rows: 1,
                            break_anywhere: true,
                            overflow_character: Some('…'),
                        };
                        ui.add(Label::new(sub_job).selectable(false));
                    }
                },
            );
        });

        let mut combined_resp = row_resp.clone() | av_resp;
        if let Some(mr) = msg_resp_opt {
            combined_resp |= mr;
        }

        let hovered = row_resp.hovered()
            || av_hovered
            || msg_hovered
            || more_hovered
            || more_open
            || combined_resp.hovered()
            || combined_resp.context_menu_opened();
        let fill = if hovered { pal.hover_bg } else { pal.card_bg };

        ui.painter().set(
            bg_idx,
            egui::Shape::Rect(egui::epaint::RectShape::new(
                row_rect,
                CornerRadius::same(10),
                fill,
                Stroke::new(1.0, pal.border),
                StrokeKind::Inside,
            )),
        );

        let clicked_card =
            !more_clicked && !av_clicked && (msg_clicked || row_resp.clicked());
        let ctx_resp = combined_resp.on_hover_cursor(CursorIcon::PointingHand);
        if av_clicked {
            state.modal = ModalKind::UserProfile(friend.uid.clone());
        } else if clicked_card {
            open_thread(state, runtime, ThreadKey::user(&friend.uid), false);
        }

        ctx_resp.context_menu(|ui| {
            draw_friend_actions_menu(ui, state, runtime, pal, friend, name);
        });
    }
}

fn db_user_has_oa_signal(user: &DbUser) -> bool {
    if zalo_proto::is_oa_account_type(user.account_type) {
        return true;
    }
    if !user.oa_info_json.trim().is_empty()
        && let Ok(val) = serde_json::from_str::<serde_json::Value>(&user.oa_info_json)
        && !val.is_null()
        && val.as_object().is_none_or(|o| !o.is_empty())
    {
        return true;
    }
    false
}

fn db_user_is_oa_verified(user: &DbUser) -> bool {
    if zalo_proto::is_oa_verified_type(user.account_type) {
        return true;
    }
    if !user.oa_info_json.trim().is_empty()
        && let Ok(val) = serde_json::from_str::<serde_json::Value>(&user.oa_info_json)
    {
        return val.get("isVerified").and_then(|v| v.as_bool()).unwrap_or(false)
            || val.get("verified").and_then(|v| v.as_bool()).unwrap_or(false)
            || val
                .get("accountType")
                .or_else(|| val.get("account_type"))
                .and_then(|v| v.as_i64())
                .is_some_and(|t| zalo_proto::is_oa_verified_type(t as i32));
    }
    false
}

fn user_has_oa_signal(state: &AppState, uid: &str) -> bool {
    if state.users.get(uid).is_some_and(db_user_has_oa_signal) {
        return true;
    }
    let tmap_key = AppState::thread_map_key(uid, ThreadType::User);
    if state.messages_by_thread.get(&tmap_key).is_some_and(|msgs| {
        msgs.iter().any(|m| {
            m.msg_type.starts_with("oa")
                || m.content_json.contains("\"oaId\"")
                || m.content_json.contains("\"oaid\"")
                || m.extra_json.contains("\"oaInfo\"")
        })
    }) {
        return true;
    }
    state
        .conversations
        .iter()
        .any(|c| c.thread_id == uid && c.title.contains("Official Account"))
}

fn draw_friend_actions_menu(
    ui: &mut egui::Ui,
    state: &mut AppState,
    runtime: &RuntimeHandle,
    pal: &ZaloPalette,
    friend: &DbUser,
    name: &str,
) {
    let lang = state.settings.ui_language.clone();
    if ui.button(tr(&lang, "Nhắn tin")).clicked() {
        open_thread(state, runtime, ThreadKey::user(&friend.uid), false);
        ui.close();
    }
    if ui.button(tr(&lang, "Xem hồ sơ")).clicked() {
        state.modal = ModalKind::UserProfile(friend.uid.clone());
        ui.close();
    }
    ui.menu_button(tr(&lang, "Chia sẻ danh thiếp"), |ui| {
        let search_id = egui::Id::unique(("friend_share_card_search", &friend.uid));
        let mut target_q = ui
            .ctx()
            .data(|d| d.get_temp::<String>(search_id).unwrap_or_default());
        ui.add(
            TextEdit::singleline(&mut target_q)
                .hint_text(tr(&lang, "Tìm người nhận..."))
                .desired_width(180.0),
        );
        ui.ctx()
            .data_mut(|d| d.insert_temp(search_id, target_q.clone()));
        ui.separator();
        let q_fold = fold_vietnamese(target_q.trim());
        let now_ms = Utc::now().timestamp_millis();
        let hidden_unlocked = state.is_hidden_unlocked(now_ms);
        let mut targets: Vec<(ThreadKey, String)> = state
            .conversations
            .iter()
            .filter(|c| c.thread_id != friend.uid && (!c.is_hidden || hidden_unlocked))
            .filter_map(|c| {
                let key = if c.thread_type == thread_type::GROUP {
                    ThreadKey::group(&c.thread_id)
                } else {
                    ThreadKey::user(&c.thread_id)
                };
                let label = if c.is_cloud {
                    tr(&lang, "Cloud của tôi").to_string()
                } else if c.thread_type == thread_type::USER {
                    state.user_display_label(&c.thread_id, &c.title)
                } else if !c.title.is_empty() {
                    c.title.clone()
                } else {
                    format!("{} {}", tr(&lang, "Nhóm"), c.thread_id)
                };
                if q_fold.is_empty() || fold_vietnamese(&label).contains(&q_fold) {
                    Some((key, label))
                } else {
                    None
                }
            })
            .collect();
        if targets.is_empty() && q_fold.is_empty() {
            for u in state.users.values() {
                if u.is_friend && u.uid != friend.uid && u.uid != state.self_uid {
                    let label = state.user_display_label(&u.uid, &u.display_name);
                    targets.push((ThreadKey::user(&u.uid), label));
                }
            }
        }
        ScrollArea::vertical()
            .id_salt(("friend_share_card_targets_scroll", &friend.uid))
            .max_height(220.0)
            .show(ui, |ui| {
                if targets.is_empty() {
                    ui.label(
                        RichText::new(tr(&lang, "Không có cuộc trò chuyện phù hợp"))
                            .size(theme::scaled_size(12.0))
                            .color(pal.text_muted),
                    );
                } else {
                    for (idx, (target_key, label)) in targets.into_iter().take(30).enumerate() {
                        let tid = target_key.thread_id.clone();
                        ui.push_id(("share_card_tgt", idx, tid), |ui| {
                            if ui.button(label).clicked() {
                                runtime.send(UiCommand::SendContactCard {
                                    thread: target_key,
                                    contact_uid: friend.uid.clone(),
                                });
                                ui.close();
                            }
                        });
                    }
                }
            });
    });
    if ui.button(tr(&lang, "Đặt tên gợi nhớ")).clicked() {
        let real_name = state.resolve_sender_real_name(&friend.uid, &friend.display_name);
        state.modal = ModalKind::AliasEdit {
            uid: friend.uid.clone(),
            current_name: real_name,
            alias_input: friend.alias.clone(),
            return_to_profile: false,
        };
        ui.close();
    }
    ui.menu_button(tr(&lang, "Gán nhãn"), |ui| {
        if state.labels.is_empty() {
            ui.label(
                RichText::new(tr(&lang, "Chưa có thẻ phân loại"))
                    .size(theme::scaled_size(12.5))
                    .color(pal.text_muted),
            );
        } else {
            let current_ids = friend_label_ids(state, &friend.uid);
            let labels = state.labels.clone();
            for lbl in &labels {
                let has_lbl = current_ids.iter().any(|id| id == &lbl.id);
                if right_drawer::menu_check_row(ui, pal, &label_display_text(lbl), has_lbl)
                    .clicked()
                {
                    let mut next = current_ids.clone();
                    if has_lbl {
                        next.retain(|id| id != &lbl.id);
                    } else {
                        next.push(lbl.id.clone());
                    }
                    runtime.send(UiCommand::SetConversationLabels {
                        thread: ThreadKey::user(&friend.uid),
                        label_ids: next,
                    });
                    ui.close();
                }
            }
        }
        ui.separator();
        if ui
            .button(RichText::new(tr(&lang, "+ Quản lý thẻ phân loại")).color(pal.accent_blue))
            .clicked()
        {
            state.modal = ModalKind::LabelManager {
                editing_id: None,
                name_input: String::new(),
                emoji_input: String::new(),
                color_idx: 0,
            };
            ui.close();
        }
    });
    if user_has_oa_signal(state, &friend.uid) {
        let oa_lbl = if friend.is_blocked {
            tr(&lang, "Bỏ chặn Official Account")
        } else {
            tr(&lang, "Chặn Official Account")
        };
        if ui
            .button(RichText::new(oa_lbl).color(if friend.is_blocked {
                pal.accent_blue
            } else {
                pal.danger_red
            }))
            .clicked()
        {
            runtime.send(UiCommand::SetOaBlocked {
                oa_id: friend.uid.clone(),
                blocked: !friend.is_blocked,
            });
            ui.close();
        }
    }
    ui.separator();
    let block_label = if friend.is_blocked {
        tr(&lang, "Bỏ chặn người này")
    } else {
        tr(&lang, "Chặn người này")
    };
    if ui
        .button(RichText::new(block_label).color(if friend.is_blocked {
            pal.accent_blue
        } else {
            pal.danger_red
        }))
        .clicked()
    {
        if friend.is_blocked {
            runtime.send(UiCommand::UnblockUser(friend.uid.clone()));
        } else {
            state.modal = ModalKind::Confirm(ConfirmAction::BlockUser {
                uid: friend.uid.clone(),
                name: name.to_string(),
            });
        }
        ui.close();
    }
    if ui
        .button(RichText::new(tr(&lang, "Xóa bạn")).color(pal.danger_red))
        .clicked()
    {
        state.modal = ModalKind::Confirm(ConfirmAction::RemoveFriend(friend.uid.clone()));
        ui.close();
    }
}

fn group_matches_list_filter(
    state: &AppState,
    group: &DbGroup,
    filter: GroupListFilter,
) -> bool {
    match filter {
        GroupListFilter::All => true,
        GroupListFilter::ManagedByMe => {
            !state.self_uid.is_empty()
                && (group.creator_id == state.self_uid
                    || group.admin_ids.contains(&state.self_uid))
        }
        GroupListFilter::Community => group.group_type >= 2,
    }
}

fn draw_groups_tab(
    ui: &mut egui::Ui,
    state: &mut AppState,
    runtime: &RuntimeHandle,
    pal: &ZaloPalette,
    sort_mode: GroupSortMode,
) {
    let lang = state.settings.ui_language.clone();
    let filter_id = egui::Id::unique("contacts_group_filter");
    let mut active_filter = ui
        .ctx()
        .data(|d| d.get_temp::<GroupListFilter>(filter_id).unwrap_or_default());

    ui.horizontal_wrapped(|ui| {
        ui.spacing_mut().item_spacing = egui::vec2(6.0, 6.0);
        for (flt, label) in [
            (GroupListFilter::All, tr(&lang, "Tất cả")),
            (GroupListFilter::ManagedByMe, tr(&lang, "Nhóm tôi quản lý")),
            (GroupListFilter::Community, tr(&lang, "Cộng đồng")),
        ] {
            if filter_chip(ui, pal, label, None, active_filter == flt).clicked() {
                active_filter = flt;
                ui.ctx().data_mut(|d| d.insert_temp(filter_id, flt));
            }
        }
    });
    ui.add_space(10.0);

    let query = fold_vietnamese(state.contacts_search.trim());
    let mut groups: Vec<DbGroup> = state
        .groups
        .values()
        .filter(|g| {
            group_matches_query(g, &query) && group_matches_list_filter(state, g, active_filter)
        })
        .cloned()
        .collect();

    match sort_mode {
        GroupSortMode::NameAsc => {
            groups.sort_by_cached_key(|g| {
                (vietnamese_sort_key(&best_group_label(g, &lang)), g.group_id.clone())
            });
        }
        GroupSortMode::NameDesc => {
            groups.sort_by_cached_key(|g| {
                std::cmp::Reverse((
                    vietnamese_sort_key(&best_group_label(g, &lang)),
                    g.group_id.clone(),
                ))
            });
        }
        GroupSortMode::RecentActivity => {
            let mut group_last_ts: HashMap<&str, i64> = HashMap::new();
            for c in &state.conversations {
                if c.thread_type == thread_type::GROUP {
                    group_last_ts
                        .entry(c.thread_id.as_str())
                        .or_insert(c.last_msg_ts);
                }
            }
            groups.sort_by_cached_key(|g| {
                let conv_ts = group_last_ts.get(g.group_id.as_str()).copied().unwrap_or(0);
                let ts = conv_ts.max(g.updated_at).max(g.created_time);
                (
                    std::cmp::Reverse(ts),
                    vietnamese_sort_key(&best_group_label(g, &lang)),
                )
            });
        }
    }

    if groups.is_empty() {
        empty_state(
            ui,
            pal,
            if !query.is_empty() || active_filter != GroupListFilter::All {
                tr(&lang, "Không tìm thấy nhóm phù hợp")
            } else {
                tr(&lang, "Chưa tham gia nhóm nào")
            },
        );
        return;
    }

    for group in &groups {
        ui.push_id(&group.group_id, |ui| {
            let name = best_group_label(group, &lang);
            let member_count = group
                .total_member
                .max(group.member_ids.len() as i32)
                .max(group.members.len() as i32);
            let subtitle = format!("{member_count} {}", tr(&lang, "thành viên"));
            let collage_tiles = if group.avatar.trim().is_empty() {
                right_drawer::ensure_group_collage_textures(state, runtime, &group.group_id);
                Some(state.group_member_tiles(&group.group_id))
            } else {
                None
            };

            let badge = if group.group_type >= 2 {
                tr(&lang, "Cộng đồng")
            } else {
                tr(&lang, "Nhóm")
            };
            let is_community = group.group_type >= 2;
            let is_owner = !state.self_uid.is_empty() && group.creator_id == state.self_uid;
            let owner_must_transfer = is_owner && member_count > 1;
            let resp = draw_clickable_group_row(
                ui,
                state,
                runtime,
                pal,
                &group.avatar,
                &name,
                &subtitle,
                badge,
                is_community,
                collage_tiles.as_deref(),
            );
            if resp.clicked() {
                open_thread(state, runtime, ThreadKey::group(&group.group_id), false);
            }
            resp.context_menu(|ui| {
                if ui.button(tr(&lang, "Nhắn tin")).clicked() {
                    open_thread(state, runtime, ThreadKey::group(&group.group_id), false);
                    ui.close();
                }
                if ui.button(tr(&lang, "Xem thông tin")).clicked() {
                    open_thread(state, runtime, ThreadKey::group(&group.group_id), true);
                    ui.close();
                }
                if ui.button(tr(&lang, "Quản lý nhóm")).clicked() {
                    right_drawer::open_group_management(
                        state,
                        runtime,
                        &group.group_id,
                        crate::state::GroupMgmtTab::Settings,
                    );
                    ui.close();
                }
                ui.separator();
                if is_owner
                    && ui
                        .button(RichText::new(tr(&lang, "Giải tán nhóm")).color(pal.danger_red))
                        .clicked()
                {
                    state.modal =
                        ModalKind::Confirm(ConfirmAction::DisperseGroup(group.group_id.clone()));
                    ui.close();
                }
                if owner_must_transfer {
                    if ui
                        .button(
                            RichText::new(tr(&lang, "Chuyển quyền Trưởng nhóm để rời nhóm"))
                                .color(pal.text_primary),
                        )
                        .clicked()
                    {
                        right_drawer::open_group_management(
                            state,
                            runtime,
                            &group.group_id,
                            crate::state::GroupMgmtTab::Members,
                        );
                        ui.close();
                    }
                    theme::action_button(
                        ui,
                        false,
                        Button::new(RichText::new(tr(&lang, "Rời nhóm")).color(pal.text_muted)),
                    )
                    .on_disabled_hover_text(tr(
                        &lang,
                        "Trưởng nhóm cần chuyển quyền trước khi rời nhóm",
                    ));
                } else if ui
                    .button(RichText::new(tr(&lang, "Rời nhóm")).color(pal.danger_red))
                    .clicked()
                {
                    state.modal = ModalKind::Confirm(ConfirmAction::LeaveGroup {
                        group_id: group.group_id.clone(),
                        silent: false,
                    });
                    ui.close();
                }
            });
            ui.add_space(6.0);
        });
    }
}

fn merged_incoming_requests(state: &AppState) -> Vec<IncomingFriendRequest> {
    let mut out = state.incoming_requests.clone();
    let mut idx_by_uid: HashMap<String, usize> = out
        .iter()
        .enumerate()
        .map(|(i, r)| (r.uid.clone(), i))
        .collect();
    for item in &state.incoming_friend_requests {
        if item.recomm_type != 2 || item.user_id.trim().is_empty() {
            continue;
        }
        let ts = if item.recomm_time > 0 {
            item.recomm_time
        } else {
            item.time
        };
        if let Some(&idx) = idx_by_uid.get(&item.user_id) {
            if ts > out[idx].ts {
                out[idx].ts = ts;
            }
            continue;
        }
        let display_name = if !item.display_name.trim().is_empty() {
            item.display_name.clone()
        } else if !item.zalo_name.trim().is_empty() {
            item.zalo_name.clone()
        } else {
            item.user_id.clone()
        };
        idx_by_uid.insert(item.user_id.clone(), out.len());
        out.push(IncomingFriendRequest {
            uid: item.user_id.clone(),
            display_name,
            avatar: item.avatar.clone(),
            message: item.message.clone(),
            ts,
        });
    }
    out.sort_by_key(|a| std::cmp::Reverse(a.ts));
    out
}

fn total_incoming_requests_count(state: &AppState) -> usize {
    merged_incoming_requests(state).len()
}

fn draw_requests_tab(
    ui: &mut egui::Ui,
    state: &mut AppState,
    runtime: &RuntimeHandle,
    pal: &ZaloPalette,
) {
    let lang = state.settings.ui_language.clone();
    let query = fold_vietnamese(state.contacts_search.trim());

    let unread_req_uids: Vec<String> = state
        .incoming_friend_requests
        .iter()
        .filter(|r| r.recomm_type == 2 && !r.is_seen && !r.user_id.trim().is_empty())
        .map(|r| r.user_id.clone())
        .collect();
    if !unread_req_uids.is_empty() {
        let marked_id = egui::Id::unique("marked_friend_requests_read_uids");
        let new_uids: Vec<String> = ui.ctx().data_mut(|d| {
            let seen = d.get_temp_mut_or_default::<HashSet<String>>(marked_id);
            unread_req_uids
                .iter()
                .filter(|uid| seen.insert((*uid).clone()))
                .cloned()
                .collect()
        });
        if !new_uids.is_empty() {
            runtime.send(UiCommand::MarkFriendRequestsRead(new_uids));
        }
    }

    if state.friend_requests_loading {
        ui.horizontal(|ui| {
            ui.spinner();
            ui.label(
                RichText::new(tr(&lang, "Đang cập nhật lời mời kết bạn và gợi ý..."))
                    .size(theme::scaled_size(12.5))
                    .color(pal.text_secondary),
            );
        });
        ui.add_space(10.0);
    }

    let incoming: Vec<IncomingFriendRequest> = merged_incoming_requests(state)
        .into_iter()
        .filter(|r| request_matches_query(state, r, &query))
        .collect();

    ui.horizontal(|ui| {
        ui.label(theme::semibold(
            format!("{} ({})", tr(&lang, "Lời mời kết bạn nhận được"), incoming.len()),
            15.0,
            pal.text_primary,
        ));
        if !unread_req_uids.is_empty() {
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                if secondary_button(ui, pal, tr(&lang, "Đánh dấu đã đọc")).clicked() {
                    for req in &mut state.incoming_friend_requests {
                        if unread_req_uids.iter().any(|uid| uid == &req.user_id) {
                            req.is_seen = true;
                        }
                    }
                    runtime.send(UiCommand::MarkFriendRequestsRead(unread_req_uids.clone()));
                }
            });
        }
    });
    ui.add_space(8.0);

    let last_read_ts = normalize_todo_ts_ms(state.contact_tab_last_read_ts);

    if incoming.is_empty() {
        ui.label(
            RichText::new(tr(&lang, "Không có lời mời kết bạn nào")).color(pal.text_muted),
        );
    } else {
        for req in &incoming {
            ui.push_id(("incoming_req", &req.uid), |ui| {
                let req_ts = normalize_todo_ts_ms(req.ts);
                let is_new_req = req_ts > 0 && req_ts > last_read_ts;
                let card_bg = if is_new_req { pal.selected_bg } else { pal.card_bg };
                let card_stroke = if is_new_req {
                    Stroke::new(1.2, pal.accent_blue.gamma_multiply(0.55))
                } else {
                    Stroke::new(1.0, pal.border)
                };
                let ts_str = format_request_ts(req.ts);
                let fallback = if req.display_name.is_empty() {
                    req.uid.as_str()
                } else {
                    req.display_name.as_str()
                };
                let name = state.user_display_label(&req.uid, fallback);
                let avt = if !req.avatar.trim().is_empty() {
                    req.avatar.clone()
                } else {
                    state.resolve_avatar_url(&req.uid).unwrap_or("").to_string()
                };
                Frame::new()
                    .fill(card_bg)
                    .corner_radius(CornerRadius::same(10))
                    .inner_margin(Margin::symmetric(14, 12))
                    .stroke(card_stroke)
                    .show(ui, |ui| {
                        let card_w = ui.available_width();
                        ui.horizontal(|ui| {
                            if avatar::draw_avatar_on(
                                ui,
                                state,
                                runtime,
                                pal,
                                &avt,
                                &name,
                                40.0,
                                false,
                                false,
                                card_bg,
                            )
                            .on_hover_cursor(CursorIcon::PointingHand)
                            .on_hover_text(tr(&lang, "Xem hồ sơ"))
                            .clicked()
                            {
                                state.modal = ModalKind::UserProfile(req.uid.clone());
                            }
                            ui.add_space(10.0);

                            let text_w = (card_w - 58.0).max(120.0);
                            ui.vertical(|ui| {
                                ui.set_width(text_w);
                                ui.spacing_mut().item_spacing.y = 3.0;
                                ui.horizontal_wrapped(|ui| {
                                    ui.spacing_mut().item_spacing.x = 8.0;
                                    if ui
                                        .add(
                                            Label::new(theme::semibold(
                                                &name,
                                                14.5,
                                                pal.text_primary,
                                            ))
                                            .sense(Sense::click())
                                            .selectable(false),
                                        )
                                        .on_hover_cursor(CursorIcon::PointingHand)
                                        .on_hover_text(tr(&lang, "Xem hồ sơ"))
                                        .clicked()
                                    {
                                        state.modal = ModalKind::UserProfile(req.uid.clone());
                                    }
                                    if is_new_req {
                                        let fg = pal.accent_blue;
                                        let bg = pal.accent_blue.gamma_multiply(0.16);
                                        let font = FontId::new(
                                            theme::scaled_size(10.5),
                                            FontFamily::Name(theme::FONT_SEMIBOLD.into()),
                                        );
                                        let galley = ui.painter().layout_no_wrap(
                                            tr(&lang, "Mới").to_string(),
                                            font,
                                            fg,
                                        );
                                        let (rect, _) = ui.allocate_exact_size(
                                            Vec2::new(
                                                galley.size().x + 12.0,
                                                galley.size().y + 2.0,
                                            ),
                                            Sense::hover(),
                                        );
                                        if ui.is_rect_visible(rect) {
                                            ui.painter().rect(
                                                rect,
                                                CornerRadius::same(6),
                                                bg,
                                                Stroke::new(
                                                    1.0,
                                                    pal.accent_blue.gamma_multiply(0.45),
                                                ),
                                                StrokeKind::Inside,
                                            );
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
                                    if !ts_str.is_empty() {
                                        ui.label(
                                            RichText::new(&ts_str)
                                                .size(theme::scaled_size(11.5))
                                                .color(pal.text_muted),
                                        );
                                    }
                                });
                                if !req.message.trim().is_empty() {
                                    ui.add(
                                        Label::new(
                                            RichText::new(req.message.as_str())
                                                .size(theme::scaled_size(13.0))
                                                .color(pal.text_secondary),
                                        )
                                        .selectable(false)
                                        .wrap(),
                                    );
                                }
                            });
                        });

                        ui.add_space(8.0);
                        let now_ms = Utc::now().timestamp_millis();
                        let pending_req_id = egui::Id::unique("pending_incoming_req_actions");
                        let mut pending_map = ui.ctx().data(|d| {
                            d.get_temp::<HashMap<String, i64>>(pending_req_id)
                                .unwrap_or_default()
                        });
                        pending_map.retain(|_, ts| now_ms - *ts < 6_000);
                        let in_flight = pending_map.contains_key(&req.uid);

                        ui.horizontal_wrapped(|ui| {
                            ui.spacing_mut().item_spacing = Vec2::new(6.0, 6.0);
                            let accept_label = if in_flight {
                                tr(&lang, "Đang xử lý...")
                            } else {
                                tr(&lang, "Đồng ý")
                            };
                            let accept_resp = theme::action_button(
                                ui,
                                !in_flight,
                                Button::new(theme::semibold(
                                    accept_label,
                                    12.5,
                                    Color32::WHITE,
                                ))
                                .fill(pal.primary_btn_bg)
                                .corner_radius(CornerRadius::same(8))
                                .min_size(Vec2::new(72.0, 30.0)),
                            );
                            accept_resp.widget_info(|| {
                                egui::WidgetInfo::labeled(
                                    egui::Role::Button,
                                    !in_flight,
                                    format!("{accept_label} — {name}"),
                                )
                            });
                            if accept_resp.clicked() {
                                pending_map.insert(req.uid.clone(), now_ms);
                                runtime.send(UiCommand::AcceptFriendRequest(req.uid.clone()));
                            }
                            let reject_label = tr(&lang, "Từ chối");
                            let reject_resp = theme::action_button(
                                ui,
                                !in_flight,
                                Button::new(
                                    RichText::new(reject_label)
                                        .size(theme::scaled_size(12.5))
                                        .color(if in_flight {
                                            pal.text_muted
                                        } else {
                                            pal.text_primary
                                        }),
                                )
                                .fill(pal.input_bg)
                                .stroke(Stroke::new(1.0, pal.border))
                                .corner_radius(CornerRadius::same(8))
                                .min_size(Vec2::new(68.0, 30.0)),
                            );
                            reject_resp.widget_info(|| {
                                egui::WidgetInfo::labeled(
                                    egui::Role::Button,
                                    !in_flight,
                                    format!("{reject_label} — {name}"),
                                )
                            });
                            if reject_resp.clicked() {
                                pending_map.insert(req.uid.clone(), now_ms);
                                runtime.send(UiCommand::RejectFriendRequest(req.uid.clone()));
                            }
                            if secondary_button(ui, pal, tr(&lang, "Nhắn tin")).clicked() {
                                open_thread(state, runtime, ThreadKey::user(&req.uid), false);
                            }
                            let block_label = tr(&lang, "Chặn");
                            let block_resp = ui
                                .add(
                                    Button::new(
                                        RichText::new(block_label)
                                            .size(theme::scaled_size(12.5))
                                            .color(pal.danger_red),
                                    )
                                    .fill(pal.input_bg)
                                    .stroke(Stroke::new(
                                        1.0,
                                        pal.danger_red.gamma_multiply(0.45),
                                    ))
                                    .corner_radius(CornerRadius::same(8))
                                    .min_size(Vec2::new(56.0, 30.0)),
                                )
                                .on_hover_cursor(CursorIcon::PointingHand);
                            block_resp.widget_info(|| {
                                egui::WidgetInfo::labeled(
                                    egui::Role::Button,
                                    true,
                                    format!("{block_label} — {name}"),
                                )
                            });
                            if block_resp.clicked() {
                                state.modal = ModalKind::Confirm(ConfirmAction::BlockUser {
                                    uid: req.uid.clone(),
                                    name: name.clone(),
                                });
                            }
                        });
                        ui.ctx()
                            .data_mut(|d| d.insert_temp(pending_req_id, pending_map));
                    });
                ui.add_space(6.0);
            });
        }
    }

    ui.add_space(18.0);

    let sent: Vec<SentFriendRequestItem> = state
        .sent_requests
        .iter()
        .filter(|r| sent_request_matches_query(state, r, &query))
        .cloned()
        .collect();

    ui.label(theme::semibold(
        format!("{} ({})", tr(&lang, "Lời mời đã gửi"), sent.len()),
        15.0,
        pal.text_primary,
    ));
    ui.add_space(8.0);

    if sent.is_empty() {
        ui.label(
            RichText::new(tr(&lang, "Chưa có lời mời nào đã gửi")).color(pal.text_muted),
        );
    } else {
        for req in &sent {
            ui.push_id(("sent_req", &req.user_id), |ui| {
                let ts_str = format_request_ts(req.f_req_info.time);
                let fallback = if !req.display_name.is_empty() {
                    req.display_name.as_str()
                } else if !req.zalo_name.is_empty() {
                    req.zalo_name.as_str()
                } else {
                    req.user_id.as_str()
                };
                let name = state.user_display_label(&req.user_id, fallback);
                let avt = if !req.avatar.trim().is_empty() {
                    req.avatar.clone()
                } else {
                    state
                        .resolve_avatar_url(&req.user_id)
                        .unwrap_or("")
                        .to_string()
                };
                Frame::new()
                    .fill(pal.card_bg)
                    .corner_radius(CornerRadius::same(10))
                    .inner_margin(Margin::symmetric(14, 12))
                    .stroke(Stroke::new(1.0, pal.border))
                    .show(ui, |ui| {
                        ui.horizontal(|ui| {
                            if avatar::draw_avatar_on(
                                ui,
                                state,
                                runtime,
                                pal,
                                &avt,
                                &name,
                                40.0,
                                false,
                                false,
                                pal.card_bg,
                            )
                            .on_hover_cursor(CursorIcon::PointingHand)
                            .on_hover_text(tr(&lang, "Xem hồ sơ"))
                            .clicked()
                            {
                                state.modal = ModalKind::UserProfile(req.user_id.clone());
                            }
                            ui.add_space(10.0);

                            let text_w = (ui.available_width() - 134.0).max(100.0);
                            ui.allocate_ui_with_layout(
                                Vec2::new(text_w, 0.0),
                                Layout::top_down(Align::LEFT),
                                |ui| {
                                    ui.set_width(text_w);
                                    ui.spacing_mut().item_spacing.y = 3.0;
                                    ui.horizontal_wrapped(|ui| {
                                        ui.spacing_mut().item_spacing.x = 8.0;
                                        if ui
                                            .add(
                                                Label::new(theme::semibold(
                                                    &name,
                                                    14.5,
                                                    pal.text_primary,
                                                ))
                                                .sense(Sense::click())
                                                .selectable(false),
                                            )
                                            .on_hover_cursor(CursorIcon::PointingHand)
                                            .on_hover_text(tr(&lang, "Xem hồ sơ"))
                                            .clicked()
                                        {
                                            state.modal =
                                                ModalKind::UserProfile(req.user_id.clone());
                                        }
                                        if !ts_str.is_empty() {
                                            ui.label(
                                                RichText::new(&ts_str)
                                                    .size(theme::scaled_size(11.5))
                                                    .color(pal.text_muted),
                                            );
                                        }
                                    });
                                    if !req.f_req_info.message.trim().is_empty() {
                                        ui.add(
                                            Label::new(
                                                RichText::new(req.f_req_info.message.as_str())
                                                    .size(theme::scaled_size(13.0))
                                                    .color(pal.text_secondary),
                                            )
                                            .selectable(false)
                                            .wrap(),
                                        );
                                    }
                                },
                            );

                            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                                if secondary_button(ui, pal, tr(&lang, "Thu hồi lời mời")).clicked()
                                {
                                    runtime
                                        .send(UiCommand::UndoFriendRequest(req.user_id.clone()));
                                    state.sent_requests.retain(|r| r.user_id != req.user_id);
                                }
                            });
                        });
                    });
                ui.add_space(6.0);
            });
        }
    }

    let mut suggestions: Vec<_> = state
        .friend_suggestions
        .iter()
        .filter(|s| {
            !s.user_id.is_empty()
                && !state.users.get(&s.user_id).is_some_and(|u| u.is_friend)
                && (query.is_empty()
                    || fold_vietnamese(&s.display_name).contains(&query)
                    || fold_vietnamese(&s.zalo_name).contains(&query)
                    || fold_vietnamese(&s.message).contains(&query)
                    || fold_vietnamese(&state.user_display_label(&s.user_id, "")).contains(&query))
        })
        .cloned()
        .collect();
    suggestions.sort_by(|a, b| {
        let ta = if a.recomm_time > 0 { a.recomm_time } else { a.time };
        let tb = if b.recomm_time > 0 { b.recomm_time } else { b.time };
        tb.cmp(&ta)
    });

    ui.add_space(18.0);
    ui.label(theme::semibold(
        format!("{} ({})", tr(&lang, "Có thể bạn quen"), suggestions.len()),
        15.0,
        pal.text_primary,
    ));
    ui.add_space(6.0);
    if !suggestions.is_empty() {
        ui.horizontal(|ui| {
            ui.spacing_mut().item_spacing.x = 8.0;
            ui.label(
                RichText::new(tr(&lang, "Lời chào kết bạn:"))
                    .size(theme::scaled_size(12.5))
                    .color(pal.text_secondary),
            );
            let field_w = ui.available_width().clamp(160.0, 340.0);
            ui.add_sized(
                Vec2::new(field_w, 28.0),
                TextEdit::singleline(&mut state.friend_suggestion_greeting)
                    .hint_text(tr(&lang, "Xin chào, kết bạn với mình nhé!")),
            );
        });
        ui.add_space(8.0);
    } else {
        ui.add_space(2.0);
    }

    if suggestions.is_empty() {
        ui.label(
            RichText::new(tr(&lang, "Chưa có gợi ý kết bạn")).color(pal.text_muted),
        );
    } else {
        let now_ms = Utc::now().timestamp_millis();
        let opt_sent_id = egui::Id::unique("optimistic_sent_friend_reqs_ts");
        let opt_dismiss_id = egui::Id::unique("pending_dismiss_sugg_ts");
        let mut opt_sent = ui
            .ctx()
            .data(|d| d.get_temp::<HashMap<String, i64>>(opt_sent_id).unwrap_or_default());
        let mut opt_dismiss = ui.ctx().data(|d| {
            d.get_temp::<HashMap<String, i64>>(opt_dismiss_id)
                .unwrap_or_default()
        });
        opt_sent.retain(|uid, ts| {
            !state.sent_requests.iter().any(|r| &r.user_id == uid) && now_ms - *ts < 12_000
        });
        opt_dismiss.retain(|_, ts| now_ms - *ts < 6_000);

        for sugg in &suggestions {
            ui.push_id(("friend_sugg", &sugg.user_id), |ui| {
                let already_sent = state.sent_requests.iter().any(|r| r.user_id == sugg.user_id)
                    || opt_sent.contains_key(&sugg.user_id);
                let dismissing = opt_dismiss.contains_key(&sugg.user_id);
                let fallback = if !sugg.display_name.is_empty() {
                    sugg.display_name.as_str()
                } else if !sugg.zalo_name.is_empty() {
                    sugg.zalo_name.as_str()
                } else {
                    sugg.user_id.as_str()
                };
                let name = state.user_display_label(&sugg.user_id, fallback);
                let avt = if !sugg.avatar.trim().is_empty() {
                    sugg.avatar.clone()
                } else {
                    state
                        .resolve_avatar_url(&sugg.user_id)
                        .unwrap_or("")
                        .to_string()
                };
                Frame::new()
                    .fill(pal.card_bg)
                    .corner_radius(CornerRadius::same(10))
                    .inner_margin(Margin::symmetric(14, 12))
                    .stroke(Stroke::new(1.0, pal.border))
                    .show(ui, |ui| {
                        ui.horizontal(|ui| {
                            if avatar::draw_avatar_on(
                                ui,
                                state,
                                runtime,
                                pal,
                                &avt,
                                &name,
                                40.0,
                                false,
                                false,
                                pal.card_bg,
                            )
                            .on_hover_cursor(CursorIcon::PointingHand)
                            .on_hover_text(tr(&lang, "Xem hồ sơ"))
                            .clicked()
                            {
                                state.modal = ModalKind::UserProfile(sugg.user_id.clone());
                            }
                            ui.add_space(10.0);

                            let text_w = (ui.available_width() - 224.0).max(100.0);
                            ui.allocate_ui_with_layout(
                                Vec2::new(text_w, 0.0),
                                Layout::top_down(Align::LEFT),
                                |ui| {
                                    ui.set_width(text_w);
                                    ui.spacing_mut().item_spacing.y = 2.0;
                                    if ui
                                        .add(
                                            Label::new(theme::semibold(
                                                &name,
                                                14.5,
                                                pal.text_primary,
                                            ))
                                            .sense(Sense::click())
                                            .selectable(false),
                                        )
                                        .on_hover_cursor(CursorIcon::PointingHand)
                                        .on_hover_text(tr(&lang, "Xem hồ sơ"))
                                        .clicked()
                                    {
                                        state.modal = ModalKind::UserProfile(sugg.user_id.clone());
                                    }
                                    let sub = if !sugg.message.trim().is_empty() {
                                        sugg.message.trim()
                                    } else {
                                        tr(&lang, "Gợi ý kết bạn")
                                    };
                                    ui.label(RichText::new(sub).size(theme::scaled_size(12.5)).color(pal.text_secondary));
                                },
                            );

                            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                                let dismiss_lbl = if dismissing {
                                    tr(&lang, "Đang ẩn...")
                                } else {
                                    tr(&lang, "Bỏ qua")
                                };
                                let dismiss_resp = theme::action_button(
                                    ui,
                                    !dismissing,
                                    Button::new(
                                        RichText::new(dismiss_lbl)
                                            .size(theme::scaled_size(12.5))
                                            .color(if dismissing {
                                                pal.text_muted
                                            } else {
                                                pal.text_primary
                                            }),
                                    )
                                    .fill(pal.input_bg)
                                    .stroke(Stroke::new(1.0, pal.border))
                                    .corner_radius(CornerRadius::same(8))
                                    .min_size(Vec2::new(72.0, 30.0)),
                                );
                                dismiss_resp.widget_info(|| {
                                    egui::WidgetInfo::labeled(
                                        egui::Role::Button,
                                        !dismissing,
                                        format!("{dismiss_lbl} — {name}"),
                                    )
                                });
                                if dismiss_resp.clicked() {
                                    opt_dismiss.insert(sugg.user_id.clone(), now_ms);
                                    runtime.send(UiCommand::DismissFriendSuggestion {
                                        uid: sugg.user_id.clone(),
                                        src: sugg.recomm_src,
                                        rec_type: sugg.recomm_type,
                                    });
                                }
                                if already_sent {
                                    let sent_lbl = tr(&lang, "Đã gửi lời mời");
                                    let sent_resp = theme::action_button(
                                        ui,
                                        false,
                                        Button::new(
                                            RichText::new(sent_lbl)
                                                .size(theme::scaled_size(12.5))
                                                .color(pal.text_muted),
                                        )
                                        .fill(pal.input_bg)
                                        .corner_radius(CornerRadius::same(8))
                                        .min_size(Vec2::new(108.0, 30.0)),
                                    );
                                    sent_resp.widget_info(|| {
                                        egui::WidgetInfo::labeled(
                                            egui::Role::Button,
                                            false,
                                            format!("{sent_lbl} — {name}"),
                                        )
                                    });
                                } else if primary_button(ui, pal, tr(&lang, "Kết bạn")).clicked() {
                                    opt_sent.insert(sugg.user_id.clone(), now_ms);
                                    let greeting = state.friend_suggestion_greeting.trim();
                                    let message = if greeting.is_empty() {
                                        tr(&lang, "Xin chào, kết bạn với mình nhé!").to_string()
                                    } else {
                                        greeting.to_string()
                                    };
                                    runtime.send(UiCommand::SendFriendRequest {
                                        user_id: sugg.user_id.clone(),
                                        message,
                                    });
                                }
                            });
                        });
                    });
                ui.add_space(6.0);
            });
        }
        ui.ctx().data_mut(|d| {
            d.insert_temp(opt_sent_id, opt_sent);
            d.insert_temp(opt_dismiss_id, opt_dismiss);
        });
    }
}

#[derive(Clone)]
struct OaEntry {
    uid: String,
    name: String,
    avatar: String,
    verified: bool,
    is_blocked: bool,
}

fn oa_verified_for_uid(state: &AppState, uid: &str) -> bool {
    if state.users.get(uid).is_some_and(db_user_is_oa_verified) {
        return true;
    }
    let tmap_key = AppState::thread_map_key(uid, ThreadType::User);
    state
        .messages_by_thread
        .get(&tmap_key)
        .is_some_and(|msgs| {
            msgs.iter().any(|m| {
                serde_json::from_str::<serde_json::Value>(&m.extra_json)
                    .ok()
                    .is_some_and(|val| {
                        let oa = val
                            .get("oaInfo")
                            .or_else(|| val.get("propertyExt").and_then(|p| p.get("oaInfo")));
                        oa.is_some_and(|o| {
                            o.get("isVerified").and_then(|v| v.as_bool()).unwrap_or(false)
                                || o.get("verified").and_then(|v| v.as_bool()).unwrap_or(false)
                                || o.get("accountType")
                                    .or_else(|| o.get("account_type"))
                                    .and_then(|v| v.as_i64())
                                    .is_some_and(|t| zalo_proto::is_oa_verified_type(t as i32))
                        }) || val
                            .get("accountType")
                            .or_else(|| val.get("account_type"))
                            .or_else(|| val.get("propertyExt").and_then(|p| p.get("accountType")))
                            .and_then(|v| v.as_i64())
                            .is_some_and(|t| zalo_proto::is_oa_verified_type(t as i32))
                    })
            })
        })
}

fn collect_oa_entries(state: &AppState) -> Vec<OaEntry> {
    let mut seen = HashSet::new();
    let mut list = Vec::new();
    for u in state.users.values() {
        if u.uid == state.self_uid || !user_has_oa_signal(state, &u.uid) {
            continue;
        }
        if seen.insert(u.uid.clone()) {
            let name = state.user_display_label(&u.uid, &u.display_name);
            let avatar = if !u.avatar.trim().is_empty() {
                u.avatar.clone()
            } else {
                state.resolve_avatar_url(&u.uid).unwrap_or("").to_string()
            };
            list.push(OaEntry {
                uid: u.uid.clone(),
                name,
                avatar,
                verified: oa_verified_for_uid(state, &u.uid),
                is_blocked: u.is_blocked,
            });
        }
    }
    for conv in &state.conversations {
        if conv.thread_type != thread_type::USER
            || conv.is_cloud
            || conv.thread_id == state.self_uid
            || !user_has_oa_signal(state, &conv.thread_id)
        {
            continue;
        }
        if seen.insert(conv.thread_id.clone()) {
            let name = state.user_display_label(&conv.thread_id, &conv.title);
            let avatar = if !conv.avatar.trim().is_empty() {
                conv.avatar.clone()
            } else {
                state
                    .resolve_avatar_url(&conv.thread_id)
                    .unwrap_or("")
                    .to_string()
            };
            let is_blocked = state
                .users
                .get(&conv.thread_id)
                .is_some_and(|u| u.is_blocked);
            list.push(OaEntry {
                uid: conv.thread_id.clone(),
                name,
                avatar,
                verified: oa_verified_for_uid(state, &conv.thread_id),
                is_blocked,
            });
        }
    }
    list.sort_by_key(|e| fold_vietnamese(&e.name));
    list
}

fn draw_official_accounts_tab(
    ui: &mut egui::Ui,
    state: &mut AppState,
    runtime: &RuntimeHandle,
    pal: &ZaloPalette,
) {
    let lang = state.settings.ui_language.clone();
    let query = fold_vietnamese(state.contacts_search.trim());
    let entries: Vec<OaEntry> = collect_oa_entries(state)
        .into_iter()
        .filter(|e| {
            query.is_empty()
                || fold_vietnamese(&e.name).contains(&query)
                || fold_vietnamese(&e.uid).contains(&query)
        })
        .collect();

    if entries.is_empty() {
        empty_state(
            ui,
            pal,
            if query.is_empty() {
                tr(&lang, "Chưa có Official Account nào")
            } else {
                tr(&lang, "Không tìm thấy Official Account phù hợp")
            },
        );
        return;
    }

    for oa in &entries {
        ui.push_id(("oa_entry", &oa.uid), |ui| {
            Frame::new()
                .fill(pal.card_bg)
                .corner_radius(CornerRadius::same(10))
                .inner_margin(Margin::symmetric(14, 12))
                .stroke(Stroke::new(1.0, pal.border))
                .show(ui, |ui| {
                    ui.horizontal(|ui| {
                        let profile_tip = tr(&lang, "Xem hồ sơ");
                        let av_resp = avatar::draw_avatar_on(
                            ui,
                            state,
                            runtime,
                            pal,
                            &oa.avatar,
                            &oa.name,
                            42.0,
                            false,
                            false,
                            pal.card_bg,
                        )
                        .on_hover_cursor(CursorIcon::PointingHand)
                        .on_hover_text(profile_tip);
                        ui.add_space(10.0);
                        let text_w = (ui.available_width() - 250.0).max(100.0);
                        let text_resp = ui
                            .allocate_ui_with_layout(
                                Vec2::new(text_w, 0.0),
                                Layout::top_down(Align::LEFT),
                                |ui| {
                                    ui.set_width(text_w);
                                    ui.spacing_mut().item_spacing.y = 3.0;
                                    ui.horizontal_wrapped(|ui| {
                                        ui.spacing_mut().item_spacing.x = 6.0;
                                        ui.add(
                                            Label::new(theme::semibold(
                                                &oa.name,
                                                14.5,
                                                pal.text_primary,
                                            ))
                                            .selectable(false),
                                        );
                                        if oa.verified {
                                            let fg = pal.accent_blue;
                                            let bg = pal.selected_bg;
                                            let font = FontId::new(
                                                theme::scaled_size(11.0),
                                                FontFamily::Name(theme::FONT_SEMIBOLD.into()),
                                            );
                                            let galley = ui.painter().layout_no_wrap(
                                                tr(&lang, "Đã xác thực").to_string(),
                                                font,
                                                fg,
                                            );
                                            let (rect, _) = ui.allocate_exact_size(
                                                Vec2::new(
                                                    galley.size().x + 12.0,
                                                    galley.size().y + 4.0,
                                                ),
                                                Sense::hover(),
                                            );
                                            if ui.is_rect_visible(rect) {
                                                ui.painter().rect_filled(
                                                    rect,
                                                    CornerRadius::same(6),
                                                    bg,
                                                );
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
                                    });
                                    if oa.is_blocked {
                                        ui.add(
                                            Label::new(
                                                RichText::new(tr(&lang, "Đang chặn tin nhắn"))
                                                    .size(theme::scaled_size(12.0))
                                                    .color(pal.danger_red),
                                            )
                                            .selectable(false),
                                        );
                                    }
                                },
                            )
                            .response;
                        let info_resp = ui
                            .interact(
                                text_resp.rect,
                                ui.make_persistent_id(("oa_info_click", &oa.uid)),
                                Sense::click(),
                            )
                            .on_hover_cursor(CursorIcon::PointingHand)
                            .on_hover_text(profile_tip);
                        info_resp.widget_info(|| {
                            egui::WidgetInfo::labeled(
                                egui::Role::Button,
                                true,
                                format!("{profile_tip} — {}", oa.name),
                            )
                        });
                        if av_resp.clicked() || info_resp.clicked() {
                            state.modal = ModalKind::UserProfile(oa.uid.clone());
                        }

                        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                            ui.spacing_mut().item_spacing.x = 6.0;
                            let block_lbl = if oa.is_blocked {
                                tr(&lang, "Bỏ chặn OA")
                            } else {
                                tr(&lang, "Chặn OA")
                            };
                            let block_col = if oa.is_blocked {
                                pal.accent_blue
                            } else {
                                pal.danger_red
                            };
                            let oa_block_resp = ui
                                .add(
                                    Button::new(
                                        RichText::new(block_lbl)
                                            .size(theme::scaled_size(12.5))
                                            .color(block_col),
                                    )
                                    .fill(pal.input_bg)
                                    .stroke(Stroke::new(1.0, pal.border))
                                    .corner_radius(CornerRadius::same(8))
                                    .min_size(Vec2::new(88.0, 30.0)),
                                )
                                .on_hover_cursor(CursorIcon::PointingHand);
                            oa_block_resp.widget_info(|| {
                                egui::WidgetInfo::labeled(
                                    egui::Role::Button,
                                    true,
                                    format!("{block_lbl} — {}", oa.name),
                                )
                            });
                            if oa_block_resp.clicked() {
                                let next_blocked = !oa.is_blocked;
                                if let Some(u) = state.users.get_mut(&oa.uid) {
                                    u.is_blocked = next_blocked;
                                }
                                runtime.send(UiCommand::SetOaBlocked {
                                    oa_id: oa.uid.clone(),
                                    blocked: next_blocked,
                                });
                            }
                            if primary_button(ui, pal, tr(&lang, "Nhắn tin")).clicked() {
                                open_thread(state, runtime, ThreadKey::user(&oa.uid), false);
                            }
                        });
                    });
                });
            ui.add_space(6.0);
        });
    }
}

fn draw_group_invites_tab(
    ui: &mut egui::Ui,
    state: &mut AppState,
    runtime: &RuntimeHandle,
    pal: &ZaloPalette,
) {
    let lang = state.settings.ui_language.clone();
    let query = fold_vietnamese(state.contacts_search.trim());
    let invites: Vec<GroupInvitationItem> = state
        .group_invitations
        .iter()
        .filter(|inv| {
            query.is_empty()
                || fold_vietnamese(&inv.name).contains(&query)
                || fold_vietnamese(&inv.desc).contains(&query)
        })
        .cloned()
        .collect();

    if invites.is_empty() {
        empty_state(
            ui,
            pal,
            if query.is_empty() {
                tr(&lang, "Không có lời mời vào nhóm nào")
            } else {
                tr(&lang, "Không tìm thấy lời mời vào nhóm phù hợp")
            },
        );
        return;
    }

    for inv in &invites {
        ui.push_id(("group_invite", &inv.group_id), |ui| {
            let group_name = if inv.name.trim().is_empty() {
                format!("{} {}", tr(&lang, "Nhóm"), inv.group_id)
            } else {
                inv.name.clone()
            };
            let inviter_name = extract_inviter_name(state, inv);
            Frame::new()
                .fill(pal.card_bg)
                .corner_radius(CornerRadius::same(10))
                .inner_margin(Margin::symmetric(14, 12))
                .stroke(Stroke::new(1.0, pal.border))
                .show(ui, |ui| {
                    ui.horizontal(|ui| {
                        let _ = avatar::draw_avatar_on(
                            ui,
                            state,
                            runtime,
                            pal,
                            &inv.avt,
                            &group_name,
                            44.0,
                            false,
                            false,
                            pal.card_bg,
                        );
                        ui.add_space(12.0);

                        let text_w = (ui.available_width() - 320.0).max(100.0);
                        ui.allocate_ui_with_layout(
                            Vec2::new(text_w, 0.0),
                            Layout::top_down(Align::LEFT),
                            |ui| {
                                ui.set_width(text_w);
                                ui.spacing_mut().item_spacing.y = 3.0;
                                ui.label(theme::semibold(&group_name, 14.5, pal.text_primary));
                                let mut meta_parts = Vec::new();
                                if inv.total_member > 0 {
                                    meta_parts.push(format!(
                                        "{} {}",
                                        inv.total_member,
                                        tr(&lang, "thành viên")
                                    ));
                                }
                                if let Some(inviter) = inviter_name.as_deref() {
                                    meta_parts.push(format!(
                                        "{}: {inviter}",
                                        tr(&lang, "Mời bởi")
                                    ));
                                }
                                if !meta_parts.is_empty() {
                                    ui.label(
                                        RichText::new(meta_parts.join(" · "))
                                            .size(theme::scaled_size(12.5))
                                            .color(pal.text_secondary),
                                    );
                                }
                                if !inv.desc.trim().is_empty() {
                                    ui.add(
                                        Label::new(
                                            RichText::new(inv.desc.trim())
                                                .size(theme::scaled_size(12.5))
                                                .color(pal.text_muted),
                                        )
                                        .selectable(false)
                                        .wrap(),
                                    );
                                }
                            },
                        );

                        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                            let decline_block_lbl = tr(&lang, "Từ chối và chặn");
                            let decline_block_resp = ui
                                .add(
                                    Button::new(
                                        RichText::new(decline_block_lbl)
                                            .size(theme::scaled_size(12.5))
                                            .color(pal.danger_red),
                                    )
                                    .fill(pal.input_bg)
                                    .stroke(Stroke::new(1.0, pal.border))
                                    .corner_radius(CornerRadius::same(8))
                                    .min_size(Vec2::new(112.0, 30.0)),
                                )
                                .on_hover_cursor(CursorIcon::PointingHand);
                            decline_block_resp.widget_info(|| {
                                egui::WidgetInfo::labeled(
                                    egui::Role::Button,
                                    true,
                                    format!("{decline_block_lbl} — {group_name}"),
                                )
                            });
                            if decline_block_resp.clicked() {
                                runtime.send(UiCommand::DeclineGroupInvitations {
                                    group_ids: vec![inv.group_id.clone()],
                                    block: true,
                                });
                                state
                                    .group_invitations
                                    .retain(|g| g.group_id != inv.group_id);
                            }
                            if secondary_button(ui, pal, tr(&lang, "Từ chối")).clicked() {
                                runtime.send(UiCommand::DeclineGroupInvitations {
                                    group_ids: vec![inv.group_id.clone()],
                                    block: false,
                                });
                                state
                                    .group_invitations
                                    .retain(|g| g.group_id != inv.group_id);
                            }
                            if primary_button(ui, pal, tr(&lang, "Tham gia")).clicked() {
                                runtime.send(UiCommand::AcceptGroupInvitation(inv.group_id.clone()));
                                state
                                    .group_invitations
                                    .retain(|g| g.group_id != inv.group_id);
                            }
                        });
                    });
                });
            ui.add_space(6.0);
        });
    }
    if state.group_invitations_has_more {
        let page_id = egui::Id::unique("group_invites_next_page");
        let next_page = ui
            .ctx()
            .data(|d| d.get_temp::<usize>(page_id).unwrap_or(2).max(2));
        ui.add_space(8.0);
        ui.vertical_centered(|ui| {
            if secondary_button(ui, pal, tr(&lang, "Tải thêm")).clicked() {
                ui.ctx().data_mut(|d| d.insert_temp(page_id, next_page + 1));
                runtime.send(UiCommand::LoadMoreGroupInvitations { page: next_page });
            }
        });
    }
}

fn extract_inviter_name(state: &AppState, inv: &GroupInvitationItem) -> Option<String> {
    if let Some(info) = &inv.inviter_info {
        let name = if !info.d_name.trim().is_empty() {
            info.d_name.trim()
        } else {
            info.zalo_name.trim()
        };
        if !info.user_id.trim().is_empty() {
            return Some(state.user_display_label(info.user_id.trim(), name));
        }
        if !name.is_empty() {
            return Some(name.to_string());
        }
    }
    for key in ["inviterName", "inviter_name", "creatorName", "senderName", "fromD"] {
        if let Some(s) = inv
            .extra
            .get(key)
            .and_then(|v| v.as_str())
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            return Some(s.to_string());
        }
    }
    for uid_key in ["inviterId", "inviter_id", "creatorId", "senderId", "uid"] {
        if let Some(uid) = inv.extra.get(uid_key).and_then(|v| {
            v.as_str()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_string)
                .or_else(|| v.as_i64().map(|n| n.to_string()))
                .or_else(|| v.as_u64().map(|n| n.to_string()))
        }) {
            return Some(state.user_display_label(&uid, &uid));
        }
    }
    if let Some(info) = &inv.gr_creator_info {
        let name = if !info.d_name.trim().is_empty() {
            info.d_name.trim()
        } else {
            info.zalo_name.trim()
        };
        if !info.user_id.trim().is_empty() {
            return Some(state.user_display_label(info.user_id.trim(), name));
        }
        if !name.is_empty() {
            return Some(name.to_string());
        }
    }
    None
}

#[allow(clippy::too_many_arguments)]
fn draw_clickable_group_row(
    ui: &mut egui::Ui,
    state: &mut AppState,
    runtime: &RuntimeHandle,
    pal: &ZaloPalette,
    avatar_url: &str,
    title: &str,
    subtitle: &str,
    type_badge: &str,
    is_community: bool,
    collage_tiles: Option<&[(Option<egui::TextureHandle>, String)]>,
) -> egui::Response {
    let lang = state.settings.ui_language.clone();
    let avail_w = ui.available_width();
    let (row_rect, mut resp) = ui.allocate_exact_size(Vec2::new(avail_w, 64.0), Sense::click());

    if ui.is_rect_visible(row_rect) {
        let bg_idx = ui.painter().add(egui::Shape::Noop);
        let inner_rect = row_rect.shrink2(Vec2::new(14.0, 10.0));
        let hovered_est = ui.rect_contains_pointer(row_rect);
        let row_bg = if hovered_est { pal.hover_bg } else { pal.card_bg };

        let mut row_ui = ui.new_child(
            UiBuilder::new()
                .max_rect(inner_rect)
                .layout(Layout::left_to_right(Align::Center)),
        );

        let av_resp = if let Some(tiles) = collage_tiles {
            avatar::draw_group_collage_avatar(&mut row_ui, 40.0, tiles, title)
        } else {
            avatar::draw_avatar_on(
                &mut row_ui,
                state,
                runtime,
                pal,
                avatar_url,
                title,
                40.0,
                false,
                false,
                row_bg,
            )
        };
        resp |= av_resp;

        row_ui.add_space(12.0);

        row_ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
            let open_label = tr(&lang, "Mở trò chuyện");
            let open_btn = ui
                .add(
                    Button::new(theme::semibold(open_label, 12.5, pal.accent_blue))
                        .fill(pal.selected_bg)
                        .stroke(Stroke::NONE)
                        .corner_radius(CornerRadius::same(8))
                        .min_size(Vec2::new(108.0, 32.0)),
                )
                .on_hover_cursor(CursorIcon::PointingHand);
            open_btn.widget_info(|| {
                egui::WidgetInfo::labeled(
                    egui::Role::Button,
                    true,
                    format!("{open_label} — {title}"),
                )
            });
            resp |= open_btn;

            ui.add_space(8.0);
            let text_w = ui.available_width().max(80.0);
            ui.allocate_ui_with_layout(
                Vec2::new(text_w, 42.0),
                Layout::top_down(Align::LEFT),
                |ui| {
                    ui.spacing_mut().item_spacing.y = 2.0;
                    if subtitle.is_empty() {
                        ui.add_space(10.0);
                    } else {
                        ui.add_space(1.0);
                    }
                    ui.horizontal(|ui| {
                        ui.spacing_mut().item_spacing.x = 6.0;
                        let title_w = (ui.available_width() - 78.0).max(60.0);
                        ui.allocate_ui_with_layout(
                            Vec2::new(title_w, 20.0),
                            Layout::left_to_right(Align::Center),
                            |ui| {
                                ui.add(
                                    Label::new(theme::semibold(title, 14.5, pal.text_primary))
                                        .selectable(false)
                                        .truncate(),
                                );
                            },
                        );
                        Frame::new()
                            .fill(if is_community {
                                pal.selected_bg
                            } else {
                                pal.input_bg
                            })
                            .corner_radius(CornerRadius::same(6))
                            .inner_margin(Margin::symmetric(6, 1))
                            .stroke(Stroke::new(1.0, pal.border))
                            .show(ui, |ui| {
                                ui.label(
                                    RichText::new(type_badge)
                                        .size(theme::scaled_size(11.0))
                                        .color(if is_community {
                                            pal.accent_blue
                                        } else {
                                            pal.text_secondary
                                        }),
                                );
                            });
                    });
                    if !subtitle.is_empty() {
                        ui.add(
                            Label::new(
                                RichText::new(subtitle)
                                    .size(theme::scaled_size(12.5))
                                    .color(pal.text_secondary),
                            )
                            .selectable(false)
                            .truncate(),
                        );
                    }
                },
            );
        });

        let fill = if resp.hovered() || resp.context_menu_opened() {
            pal.hover_bg
        } else {
            pal.card_bg
        };
        ui.painter().set(
            bg_idx,
            egui::Shape::Rect(egui::epaint::RectShape::new(
                row_rect,
                CornerRadius::same(10),
                fill,
                Stroke::new(1.0, pal.border),
                StrokeKind::Inside,
            )),
        );
    }

    resp.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Button, true, title));
    resp.on_hover_cursor(CursorIcon::PointingHand)
}

fn open_add_friend_modal(state: &mut AppState) {
    let greeting = tr(&state.settings.ui_language, "Xin chào, kết bạn với mình nhé!").to_string();
    state.modal = ModalKind::AddFriend {
        phone: String::new(),
        searching: false,
        result: None,
        greeting,
        error: None,
    };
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

fn open_thread(state: &mut AppState, runtime: &RuntimeHandle, key: ThreadKey, open_drawer: bool) {
    if is_locked_hidden_thread(state, &key) {
        if state.selected_thread.as_ref() == Some(&key) {
            state.selected_thread = None;
            state.right_drawer_open = false;
        }
        state.nav_tab = NavTab::Messages;
        return;
    }
    state.nav_tab = NavTab::Messages;
    state.selected_thread = Some(key.clone());
    state.in_chat_search_open = false;
    state.in_chat_search_query.clear();
    state.in_chat_search_results.clear();
    if open_drawer {
        state.right_drawer_open = true;
    }
    runtime.send(UiCommand::SelectConversation(key));
}

fn user_matches_query(u: &DbUser, query: &str) -> bool {
    if query.is_empty() {
        return true;
    }
    fold_vietnamese(&u.alias).contains(query)
        || fold_vietnamese(&u.display_name).contains(query)
        || fold_vietnamese(&u.zalo_name).contains(query)
        || fold_vietnamese(&u.phone).contains(query)
}

fn group_matches_query(g: &DbGroup, query: &str) -> bool {
    if query.is_empty() {
        return true;
    }
    fold_vietnamese(&g.name).contains(query) || fold_vietnamese(&g.description).contains(query)
}

fn request_matches_query(state: &AppState, r: &IncomingFriendRequest, query: &str) -> bool {
    if query.is_empty() {
        return true;
    }
    let resolved = fold_vietnamese(&state.user_display_label(&r.uid, &r.display_name));
    resolved.contains(query)
        || fold_vietnamese(&r.display_name).contains(query)
        || fold_vietnamese(&r.message).contains(query)
}

fn sent_request_matches_query(
    state: &AppState,
    r: &SentFriendRequestItem,
    query: &str,
) -> bool {
    if query.is_empty() {
        return true;
    }
    let resolved = fold_vietnamese(&state.user_display_label(&r.user_id, &r.display_name));
    resolved.contains(query)
        || fold_vietnamese(&r.display_name).contains(query)
        || fold_vietnamese(&r.zalo_name).contains(query)
        || fold_vietnamese(&r.f_req_info.message).contains(query)
}

fn format_request_ts(ts: i64) -> String {
    if ts <= 0 {
        return String::new();
    }
    let ts_ms = if ts < 10_000_000_000 {
        ts.saturating_mul(1000)
    } else {
        ts
    };
    format_short_time(ts_ms)
}

fn normalize_vi_upper(ch: char) -> char {
    match ch {
        'Đ' | 'đ' => 'D',
        'Á' | 'À' | 'Ả' | 'Ã' | 'Ạ' | 'Ă' | 'Ắ' | 'Ằ' | 'Ẳ' | 'Ẵ' | 'Ặ' | 'Â' | 'Ấ'
        | 'Ầ' | 'Ẩ' | 'Ẫ' | 'Ậ' | 'á' | 'à' | 'ả' | 'ã' | 'ạ' | 'ă' | 'ắ' | 'ằ' | 'ẳ' | 'ẵ'
        | 'ặ' | 'â' | 'ấ' | 'ầ' | 'ẩ' | 'ẫ' | 'ậ' => 'A',
        'É' | 'È' | 'Ẻ' | 'Ẽ' | 'Ẹ' | 'Ê' | 'Ế' | 'Ề' | 'Ể' | 'Ễ' | 'Ệ' | 'é' | 'è' | 'ẻ'
        | 'ẽ' | 'ẹ' | 'ê' | 'ế' | 'ề' | 'ể' | 'ễ' | 'ệ' => 'E',
        'Í' | 'Ì' | 'Ỉ' | 'Ĩ' | 'Ị' | 'í' | 'ì' | 'ỉ' | 'ĩ' | 'ị' => 'I',
        'Ó' | 'Ò' | 'Ỏ' | 'Õ' | 'Ọ' | 'Ô' | 'Ố' | 'Ồ' | 'Ổ' | 'Ỗ' | 'Ộ' | 'Ơ' | 'Ớ'
        | 'Ờ' | 'Ở' | 'Ỡ' | 'Ợ' | 'ó' | 'ò' | 'ỏ' | 'õ' | 'ọ' | 'ô' | 'ố' | 'ồ' | 'ổ' | 'ỗ'
        | 'ộ' | 'ơ' | 'ớ' | 'ờ' | 'ở' | 'ỡ' | 'ợ' => 'O',
        'Ú' | 'Ù' | 'Ủ' | 'Ũ' | 'Ụ' | 'Ư' | 'Ứ' | 'Ừ' | 'Ử' | 'Ữ' | 'Ự' | 'ú' | 'ù' | 'ủ'
        | 'ũ' | 'ụ' | 'ư' | 'ứ' | 'ừ' | 'ử' | 'ữ' | 'ự' => 'U',
        'Ý' | 'Ỳ' | 'Ỷ' | 'Ỹ' | 'Ỵ' | 'ý' | 'ỳ' | 'ỷ' | 'ỹ' | 'ỵ' => 'Y',
        other => other.to_uppercase().next().unwrap_or(other),
    }
}

fn vietnamese_sort_key(label: &str) -> String {
    label
        .trim()
        .chars()
        .filter(|c| !('\u{0300}'..='\u{036F}').contains(c))
        .map(|c| normalize_vi_upper(c).to_ascii_lowercase())
        .collect()
}

fn friend_section_key(label: &str) -> char {
    match label.trim().chars().next() {
        Some(ch) => {
            let norm = normalize_vi_upper(ch);
            if norm.is_ascii_alphabetic() {
                norm
            } else {
                '#'
            }
        }
        None => '#',
    }
}

fn best_user_label(u: &DbUser) -> &str {
    if !u.alias.trim().is_empty() {
        u.alias.trim()
    } else if !u.display_name.is_empty() {
        &u.display_name
    } else if !u.zalo_name.is_empty() {
        &u.zalo_name
    } else {
        &u.uid
    }
}

fn best_group_label(g: &DbGroup, lang: &str) -> String {
    if !g.name.is_empty() {
        g.name.clone()
    } else {
        format!("{} {}", tr(lang, "Nhóm"), g.group_id)
    }
}

fn empty_state(ui: &mut egui::Ui, pal: &ZaloPalette, msg: &str) {
    ui.add_space(40.0);
    ui.vertical_centered(|ui| {
        ui.label(RichText::new(msg).color(pal.text_muted));
    });
}

fn primary_button(ui: &mut egui::Ui, pal: &ZaloPalette, text: &str) -> egui::Response {
    let resp = ui
        .add(
            Button::new(theme::semibold(text, 13.0, Color32::WHITE))
                .fill(pal.primary_btn_bg)
                .stroke(Stroke::NONE)
                .corner_radius(CornerRadius::same(8))
                .min_size(Vec2::new(82.0, 30.0)),
        )
        .on_hover_cursor(CursorIcon::PointingHand);
    motion::paint_press_feedback(ui, &resp, 8.0, true);
    resp.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Button, true, text));
    resp
}

fn secondary_button(ui: &mut egui::Ui, pal: &ZaloPalette, text: &str) -> egui::Response {
    let resp = ui
        .add(
            Button::new(RichText::new(text).size(theme::scaled_size(13.0)).color(pal.text_primary))
                .fill(pal.input_bg)
                .stroke(Stroke::new(1.0, pal.border))
                .corner_radius(CornerRadius::same(8))
                .min_size(Vec2::new(82.0, 30.0)),
        )
        .on_hover_cursor(CursorIcon::PointingHand);
    motion::paint_press_feedback(ui, &resp, 8.0, pal.card_bg.r() < 128);
    resp.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Button, true, text));
    resp
}

fn normalize_cloud_delete_media_type(raw: &str, fallback: &str) -> String {
    match raw.trim().to_ascii_lowercase().as_str() {
        "media" | "photo" | "image" | "video" | "gif" | "chat.photo" | "chat.video.msg"
        | "chat.gif" => "media".to_string(),
        "file" | "share.file" | "document" => "file".to_string(),
        "link" | "web" | "webcontent" | "chat.link" | "chat.webcontent" | "chat.webcontent.v2" => {
            "link".to_string()
        }
        _ => fallback.to_string(),
    }
}

fn find_cloud_store_item(
    state: &AppState,
    map_key: &str,
    url: &str,
    msg_id: Option<&str>,
    fallback_type: &str,
) -> Option<(String, String)> {
    let items = state.media_store_by_thread.get(map_key)?;
    let trimmed_url = url.trim();
    let trimmed_mid = msg_id.map(str::trim).filter(|s| !s.is_empty());
    let matched = items.iter().find(|it| {
        if it.item_id.trim().is_empty() {
            return false;
        }
        trimmed_mid.is_some_and(|mid| it.item_id.trim() == mid)
            || (!trimmed_url.is_empty()
                && (it.url.trim() == trimmed_url || it.thumb_url.trim() == trimmed_url))
    })?;
    let media_type = normalize_cloud_delete_media_type(&matched.media_type, fallback_type);
    Some((media_type, matched.item_id.trim().to_string()))
}

#[derive(Clone)]
struct CloudBatchDeleteConfirm {
    label: String,
    msgs: Vec<DbMessage>,
    store_items: Vec<(String, String)>,
    clear_batch_selection: bool,
}

type CloudExportToastSlot = Arc<Mutex<Option<(String, bool)>>>;

fn cloud_export_toast_slot(ctx: &egui::Context) -> CloudExportToastSlot {
    let id = egui::Id::unique("cloud_export_toast_slot");
    ctx.data_mut(|d| {
        if let Some(slot) = d.get_temp::<CloudExportToastSlot>(id) {
            return slot;
        }
        let slot = Arc::new(Mutex::new(None));
        d.insert_temp(id, slot.clone());
        slot
    })
}

fn spawn_cloud_selected_export_dialog(
    ctx: &egui::Context,
    cloud_key: &ThreadKey,
    selected_msgs: &[DbMessage],
    selected_store_items: &[DbMediaStoreItem],
    lang: &str,
) {
    let payload = serde_json::json!({
        "exported_at": Utc::now().timestamp_millis(),
        "thread_id": cloud_key.thread_id,
        "thread_type": cloud_key.db_type(),
        "selected_count": selected_msgs.len() + selected_store_items.len(),
        "messages": selected_msgs,
        "media_store_items": selected_store_items,
    });
    let Ok(json_text) = serde_json::to_string_pretty(&payload) else {
        return;
    };
    let default_name = format!(
        "zalo_cloud_selected_{}_{}.json",
        cloud_key.thread_id,
        Utc::now().format("%Y%m%d_%H%M%S")
    );
    let title = tr(lang, "Xuất mục đã chọn").to_string();
    let ok_prefix = tr(lang, "Đã xuất các mục đã chọn tại").to_string();
    let err_prefix = tr(lang, "Không ghi được tệp xuất").to_string();
    let slot = cloud_export_toast_slot(ctx);
    let ctx_clone = ctx.clone();
    std::thread::spawn(move || {
        let Some(path) = rfd::FileDialog::new()
            .add_filter("JSON", &["json"])
            .set_file_name(&default_name)
            .set_title(&title)
            .save_file()
        else {
            return;
        };
        let notice = match std::fs::write(&path, json_text.as_bytes()) {
            Ok(()) => (format!("{ok_prefix}: {}", path.display()), false),
            Err(err) => (format!("{err_prefix}: {err}"), true),
        };
        if let Ok(mut guard) = slot.lock() {
            *guard = Some(notice);
        }
        ctx_clone.request_repaint();
    });
}

fn store_item_to_forward_msg(cloud_key: &ThreadKey, item: &DbMediaStoreItem) -> DbMessage {
    let mt = item.media_type.trim().to_ascii_lowercase();
    let norm = normalize_cloud_delete_media_type(&mt, "");
    let url = if !item.url.trim().is_empty() {
        item.url.clone()
    } else {
        item.thumb_url.clone()
    };
    let thumb = if !item.thumb_url.trim().is_empty() {
        item.thumb_url.clone()
    } else {
        url.clone()
    };
    let (msg_type, content_text, content_json) = match norm.as_str() {
        "file" => (
            "share.file".to_string(),
            item.title.clone(),
            serde_json::json!({
                "href": url,
                "title": item.title,
                "params": serde_json::json!({ "fileSize": item.file_size }).to_string(),
            })
            .to_string(),
        ),
        "link" => (
            "chat.link".to_string(),
            url.clone(),
            serde_json::json!({
                "href": url,
                "title": item.title,
                "thumb": thumb,
            })
            .to_string(),
        ),
        "media" => {
            let is_video = mt == "video"
                || mt == "chat.video.msg"
                || (mt == "media"
                    && (item.sub_type == 2
                        || item.duration > 0
                        || right_drawer::is_video_url(&url)));
            let mtype = if is_video {
                "chat.video.msg"
            } else {
                "chat.photo"
            };
            (
                mtype.to_string(),
                item.title.clone(),
                serde_json::json!({
                    "href": url,
                    "thumb": thumb,
                    "title": item.title,
                    "params": serde_json::json!({
                        "hd": url,
                        "duration": item.duration,
                    })
                    .to_string(),
                })
                .to_string(),
            )
        }
        _ => ("webchat".to_string(), url, String::new()),
    };
    DbMessage {
        thread_id: cloud_key.thread_id.clone(),
        thread_type: cloud_key.db_type(),
        msg_type,
        content_text,
        content_json,
        ts: item.ts,
        ..Default::default()
    }
}

fn cloud_delete_confirm_id(cloud_uid: &str) -> egui::Id {
    egui::Id::unique(("cloud_store_delete_confirm", cloud_uid))
}

fn request_cloud_store_delete(
    ui: &egui::Ui,
    cloud_uid: &str,
    label: String,
    media_type: String,
    item_id: String,
) {
    ui.ctx().data_mut(|d| {
        d.insert_temp(
            cloud_delete_confirm_id(cloud_uid),
            Some(CloudBatchDeleteConfirm {
                label,
                msgs: Vec::new(),
                store_items: vec![(media_type, item_id)],
                clear_batch_selection: false,
            }),
        );
    });
}

fn request_cloud_batch_delete(
    ui: &egui::Ui,
    cloud_uid: &str,
    label: String,
    msgs: Vec<DbMessage>,
    store_items: Vec<(String, String)>,
) {
    ui.ctx().data_mut(|d| {
        d.insert_temp(
            cloud_delete_confirm_id(cloud_uid),
            Some(CloudBatchDeleteConfirm {
                label,
                msgs,
                store_items,
                clear_batch_selection: true,
            }),
        );
    });
}

fn draw_cloud_store_delete_modal(
    ui: &mut egui::Ui,
    runtime: &RuntimeHandle,
    pal: &ZaloPalette,
    dark_mode: bool,
    cloud_key: &ThreadKey,
    lang: &str,
) {
    let confirm_id = cloud_delete_confirm_id(cloud_key.thread_id.as_str());
    let pending = ui.ctx().data(|d| {
        d.get_temp::<Option<CloudBatchDeleteConfirm>>(confirm_id)
            .flatten()
    });
    let Some(confirm) = pending else {
        return;
    };

    let modal_id = egui::Id::unique("modal_confirm_cloud_store_delete");
    let enter_id = modal_id.with("m_modal_enter");
    let t = motion::enter_t(ui.ctx(), enter_id, 1, motion::DUR_MODAL);
    let mut frame = Frame::new()
        .fill(pal.card_bg)
        .corner_radius(CornerRadius::same(12))
        .inner_margin(Margin::same(18))
        .stroke(Stroke::new(1.0, pal.border))
        .shadow(theme::modal_shadow(dark_mode));
    if t < 0.999 {
        frame.fill = frame.fill.gamma_multiply(t);
        frame.stroke.color = frame.stroke.color.gamma_multiply(t);
        frame.shadow.color = frame.shadow.color.gamma_multiply(t);
    }

    let mut clear_pending = false;
    let resp = egui::Modal::new(modal_id)
        .backdrop_color(pal.scrim_bg.gamma_multiply(t))
        .area(
            egui::Modal::default_area(modal_id)
                .anchor(Align2::CENTER_CENTER, Vec2::new(0.0, (1.0 - t) * 12.0)),
        )
        .frame(frame)
        .show(ui.ctx(), |ui| {
            if t < 0.999 {
                ui.multiply_opacity(t);
            }
            let max_w = (ui.ctx().content_rect().width() - 48.0).clamp(260.0, 420.0);
            ui.set_min_width(300.0_f32.min(max_w));
            ui.set_max_width(max_w);
            ui.label(theme::semibold(
                tr(lang, "Xóa khỏi Cloud"),
                16.5,
                pal.text_primary,
            ));
            ui.add_space(10.0);
            ui.add(
                Label::new(
                    RichText::new(format!(
                        "{} \"{}\" {}",
                        tr(lang, "Bạn có chắc muốn xóa"),
                        confirm.label,
                        tr(lang, "khỏi Cloud?")
                    ))
                    .size(theme::scaled_size(13.5))
                    .color(pal.text_secondary),
                )
                .selectable(false)
                .wrap(),
            );
            ui.add_space(16.0);
            ui.allocate_ui_with_layout(
                Vec2::new(ui.available_width(), 34.0),
                Layout::right_to_left(Align::Center),
                |ui| {
                    if ui.button(tr(lang, "Hủy")).clicked() {
                        clear_pending = true;
                    }
                    if ui
                        .add(
                            Button::new(theme::semibold(tr(lang, "Xóa"), 13.5, Color32::WHITE))
                                .fill(pal.danger_btn_bg)
                                .min_size(Vec2::new(84.0, 32.0)),
                        )
                        .on_hover_cursor(CursorIcon::PointingHand)
                        .clicked()
                    {
                        if !confirm.msgs.is_empty() {
                            runtime.send(UiCommand::DeleteMessagesBatch {
                                thread: cloud_key.clone(),
                                msgs: confirm.msgs.clone(),
                                only_me: true,
                            });
                        }
                        for (media_type, item_id) in &confirm.store_items {
                            runtime.send(UiCommand::DeleteCloudMediaItem {
                                thread: cloud_key.clone(),
                                media_type: media_type.clone(),
                                item_id: item_id.clone(),
                            });
                        }
                        if confirm.clear_batch_selection {
                            let sel_id = egui::Id::unique((
                                "cloud_batch_selected",
                                cloud_key.thread_id.as_str(),
                            ));
                            ui.ctx().data_mut(|d| {
                                d.insert_temp(sel_id, HashSet::<String>::new());
                            });
                        }
                        clear_pending = true;
                    }
                },
            );
        });

    if resp.should_close() || clear_pending {
        ui.ctx()
            .data_mut(|d| d.insert_temp::<Option<CloudBatchDeleteConfirm>>(confirm_id, None));
        motion::reset_enter(ui.ctx(), enter_id);
    }
}

pub fn draw_cloud_workspace(ui: &mut egui::Ui, state: &mut AppState, runtime: &RuntimeHandle) {
    let pal = theme::resolve_palette(
        state.theme,
        state.settings.accent_preset,
        state.settings.high_contrast_override,
    );
    let dark_mode = theme::resolve_dark_mode(state.theme);
    let lang = state.settings.ui_language.clone();
    let cloud_uid = if !state.send2me_id.is_empty() {
        state.send2me_id.clone()
    } else {
        state.self_uid.clone()
    };

    egui::CentralPanel::default()
        .frame(Frame::new().fill(pal.chat_bg))
        .show(ui, |ui| {
            ui.spacing_mut().item_spacing = Vec2::ZERO;

            if cloud_uid.is_empty() {
                empty_state(ui, &pal, tr(&lang, "Chưa đồng bộ được Cloud của tôi"));
                return;
            }

            let cloud_key = ThreadKey::user(&cloud_uid);
            let map_key = AppState::thread_map_key(&cloud_key.thread_id, cloud_key.thread_type);
            let boot_id = ui.make_persistent_id(("cloud_boot_fetch", &cloud_uid));
            let boot_done = ui.ctx().data(|d| d.get_temp::<bool>(boot_id).unwrap_or(false));
            if !boot_done {
                ui.ctx().data_mut(|d| d.insert_temp(boot_id, true));
                if state
                    .media_store_by_thread
                    .get(&map_key)
                    .is_none_or(Vec::is_empty)
                {
                    for media_type in [
                        RightDrawerMediaTab::Images,
                        RightDrawerMediaTab::Files,
                        RightDrawerMediaTab::Links,
                        RightDrawerMediaTab::Voice,
                    ] {
                        runtime.send(UiCommand::FetchMediaStorePage {
                            thread: cloud_key.clone(),
                            media_type,
                            last_id: None,
                        });
                    }
                }
                if state
                    .voice_items_by_thread
                    .get(&map_key)
                    .is_none_or(Vec::is_empty)
                {
                    runtime.send(UiCommand::LoadThreadVoiceItems {
                        thread: cloud_key.clone(),
                    });
                }
                if state
                    .messages_by_thread
                    .get(&map_key)
                    .is_none_or(Vec::is_empty)
                {
                    runtime.send(UiCommand::ReloadLatestMessages(cloud_key.clone()));
                }
            }

            let export_slot = cloud_export_toast_slot(ui.ctx());
            if let Ok(mut guard) = export_slot.lock()
                && let Some((msg, is_err)) = guard.take()
            {
                state.show_toast(msg, is_err);
            }

            let auto_send_id = egui::Id::unique(("cloud_auto_send_picked", cloud_uid.as_str()));
            let prev_pending_id =
                egui::Id::unique(("cloud_auto_send_prev_pending", cloud_uid.as_str()));
            let canceled_id = egui::Id::unique(("cloud_auto_send_canceled", cloud_uid.as_str()));
            let armed_global_id = egui::Id::unique("cloud_auto_send_armed");
            let last_frame_id = egui::Id::unique(("cloud_workspace_last_frame", cloud_uid.as_str()));

            let frame_nr = ui.ctx().cumulative_frame_nr();
            let last_frame = ui
                .ctx()
                .data(|d| d.get_temp::<u64>(last_frame_id).unwrap_or(0));
            let left_and_returned = last_frame > 0 && frame_nr > last_frame.saturating_add(1);
            let canceled = ui
                .ctx()
                .data(|d| d.get_temp::<bool>(canceled_id).unwrap_or(false));

            let mut auto_send_armed = ui
                .ctx()
                .data(|d| d.get_temp::<bool>(auto_send_id).unwrap_or(false));
            let prev_pending = ui
                .ctx()
                .data(|d| d.get_temp::<usize>(prev_pending_id).unwrap_or(0));

            if canceled || left_and_returned {
                auto_send_armed = false;
                ui.ctx().data_mut(|d| {
                    d.insert_temp(auto_send_id, false);
                    d.insert_temp(armed_global_id, false);
                    if canceled {
                        d.insert_temp(canceled_id, false);
                    }
                });
            }

            let current_pending = state
                .drafts
                .get(&cloud_key)
                .map_or(0, |d| d.attachments.len());
            if auto_send_armed && current_pending > prev_pending {
                if let Some(draft) = state.drafts.get_mut(&cloud_key) {
                    let attachments = std::mem::take(&mut draft.attachments);
                    if !attachments.is_empty() {
                        runtime.send(UiCommand::SendMessage {
                            thread: cloud_key.clone(),
                            text: String::new(),
                            mentions: Vec::new(),
                            reply_to: Box::new(None),
                            attachments,
                            urgency: 0,
                            styles: Vec::new(),
                            parsed_link: Box::new(None),
                        });
                    }
                }
                auto_send_armed = false;
                ui.ctx().data_mut(|d| {
                    d.insert_temp(auto_send_id, false);
                    d.insert_temp(armed_global_id, false);
                });
            }
            let updated_pending = state
                .drafts
                .get(&cloud_key)
                .map_or(0, |d| d.attachments.len());
            ui.ctx().data_mut(|d| {
                d.insert_temp(auto_send_id, auto_send_armed);
                d.insert_temp(prev_pending_id, updated_pending);
                d.insert_temp(last_frame_id, frame_nr);
            });

            draw_cloud_header(ui, state, runtime, &pal, &cloud_key);

            ScrollArea::vertical()
                .id_salt("cloud_workspace_scroll")
                .auto_shrink([false, false])
                .show(ui, |ui| {
                    Frame::new()
                        .inner_margin(Margin::symmetric(24, 16))
                        .show(ui, |ui| {
                            draw_cloud_pending_bar(ui, state, runtime, &pal, &cloud_key);
                            draw_cloud_quick_note_bar(ui, state, runtime, &pal, &cloud_key);
                            draw_cloud_filter_bar(ui, state, &pal, &cloud_uid);
                            ui.add_space(14.0);
                            draw_cloud_content(ui, state, runtime, &pal, &cloud_key, &map_key);
                        });
                });

            draw_cloud_store_delete_modal(ui, runtime, &pal, dark_mode, &cloud_key, &lang);
        });
}

fn cloud_active_tab(ui: &egui::Ui, state: &AppState, cloud_uid: &str) -> CloudWorkspaceTab {
    let tab_id = ui.make_persistent_id(("cloud_workspace_tab", cloud_uid));
    ui.ctx()
        .data(|d| d.get_temp::<CloudWorkspaceTab>(tab_id))
        .unwrap_or(match state.cloud_media_filter {
            CloudMediaFilter::All => CloudWorkspaceTab::All,
            CloudMediaFilter::Media => CloudWorkspaceTab::Media,
            CloudMediaFilter::Files => CloudWorkspaceTab::Files,
            CloudMediaFilter::Links => CloudWorkspaceTab::Links,
        })
}

fn set_cloud_active_tab(
    ui: &egui::Ui,
    state: &mut AppState,
    cloud_uid: &str,
    tab: CloudWorkspaceTab,
) {
    let tab_id = ui.make_persistent_id(("cloud_workspace_tab", cloud_uid));
    ui.ctx().data_mut(|d| d.insert_temp(tab_id, tab));
    match tab {
        CloudWorkspaceTab::All => state.cloud_media_filter = CloudMediaFilter::All,
        CloudWorkspaceTab::Media => state.cloud_media_filter = CloudMediaFilter::Media,
        CloudWorkspaceTab::Files => state.cloud_media_filter = CloudMediaFilter::Files,
        CloudWorkspaceTab::Links => state.cloud_media_filter = CloudMediaFilter::Links,
        CloudWorkspaceTab::Voice | CloudWorkspaceTab::Notes => {}
    }
}

fn draw_cloud_header(
    ui: &mut egui::Ui,
    state: &mut AppState,
    runtime: &RuntimeHandle,
    pal: &ZaloPalette,
    cloud_key: &ThreadKey,
) {
    let avail_w = ui.available_width();
    let (header_rect, _) = ui.allocate_exact_size(Vec2::new(avail_w, HEADER_HEIGHT), Sense::hover());
    if !ui.is_rect_visible(header_rect) {
        return;
    }

    let lang = state.settings.ui_language.clone();
    if !theme::is_glass_theme(state.theme) {
        ui.painter()
            .rect_filled(header_rect, CornerRadius::ZERO, pal.header_bg);
    }
    ui.painter().hline(
        header_rect.x_range(),
        header_rect.bottom() - 0.5,
        Stroke::new(1.0, pal.divider),
    );

    let inner = header_rect.shrink2(Vec2::new(20.0, 0.0));
    let mut hdr_ui = ui.new_child(
        UiBuilder::new()
            .max_rect(inner)
            .layout(Layout::right_to_left(Align::Center)),
    );
    hdr_ui.spacing_mut().item_spacing.x = 10.0;

    let auto_send_id = egui::Id::unique(("cloud_auto_send_picked", cloud_key.thread_id.as_str()));
    let prev_pending_id = egui::Id::unique((
        "cloud_auto_send_prev_pending",
        cloud_key.thread_id.as_str(),
    ));
    let canceled_id = egui::Id::unique(("cloud_auto_send_canceled", cloud_key.thread_id.as_str()));
    let armed_global_id = egui::Id::unique("cloud_auto_send_armed");
    if primary_button(&mut hdr_ui, pal, tr(&lang, "Tải tệp lên ngay")).clicked() {
        let pending_now = state
            .drafts
            .get(cloud_key)
            .map_or(0, |d| d.attachments.len());
        ui.ctx().data_mut(|d| {
            d.insert_temp(canceled_id, false);
            d.insert_temp(auto_send_id, true);
            d.insert_temp(armed_global_id, true);
            d.insert_temp(prev_pending_id, pending_now);
        });
        runtime.send(UiCommand::PickFilesForComposer(cloud_key.clone()));
    }
    if secondary_button(&mut hdr_ui, pal, tr(&lang, "Chọn vào hàng chờ")).clicked() {
        let pending_now = state
            .drafts
            .get(cloud_key)
            .map_or(0, |d| d.attachments.len());
        ui.ctx().data_mut(|d| {
            d.insert_temp(canceled_id, false);
            d.insert_temp(auto_send_id, false);
            d.insert_temp(armed_global_id, false);
            d.insert_temp(prev_pending_id, pending_now);
        });
        runtime.send(UiCommand::PickFilesForComposer(cloud_key.clone()));
    }
    if secondary_button(&mut hdr_ui, pal, tr(&lang, "Mở cửa sổ chat Cloud")).clicked() {
        ui.ctx().data_mut(|d| {
            d.insert_temp(auto_send_id, false);
            d.insert_temp(armed_global_id, false);
        });
        state.selected_thread = Some(cloud_key.clone());
        state.nav_tab = NavTab::Messages;
        runtime.send(UiCommand::SelectConversation(cloud_key.clone()));
    }
    if secondary_button(&mut hdr_ui, pal, tr(&lang, "Làm mới")).clicked() {
        runtime.send(UiCommand::ReloadLatestMessages(cloud_key.clone()));
        runtime.send(UiCommand::LoadThreadVoiceItems {
            thread: cloud_key.clone(),
        });
        for media_type in [
            RightDrawerMediaTab::Images,
            RightDrawerMediaTab::Files,
            RightDrawerMediaTab::Links,
            RightDrawerMediaTab::Voice,
        ] {
            runtime.send(UiCommand::FetchMediaStorePage {
                thread: cloud_key.clone(),
                media_type,
                last_id: None,
            });
        }
    }

    let left_w = hdr_ui.available_width().max(120.0);
    hdr_ui.allocate_ui_with_layout(
        Vec2::new(left_w, HEADER_HEIGHT),
        Layout::left_to_right(Align::Center),
        |ui| {
            ui.spacing_mut().item_spacing.x = 10.0;
            let (icon_rect, _) = ui.allocate_exact_size(Vec2::splat(24.0), Sense::hover());
            icons::paint_icon(
                ui.painter(),
                icon_rect.center(),
                20.0,
                IconKind::Cloud,
                pal.accent_blue,
            );
            ui.label(theme::semibold(
                tr(&lang, "Cloud của tôi"),
                16.5,
                pal.text_primary,
            ));
        },
    );
}

fn draw_cloud_pending_bar(
    ui: &mut egui::Ui,
    state: &mut AppState,
    runtime: &RuntimeHandle,
    pal: &ZaloPalette,
    cloud_key: &ThreadKey,
) {
    let lang = state.settings.ui_language.clone();
    let auto_send_id = egui::Id::unique(("cloud_auto_send_picked", cloud_key.thread_id.as_str()));
    let prev_pending_id = egui::Id::unique((
        "cloud_auto_send_prev_pending",
        cloud_key.thread_id.as_str(),
    ));
    let armed_global_id = egui::Id::unique("cloud_auto_send_armed");
    let auto_armed = ui
        .ctx()
        .data(|d| d.get_temp::<bool>(auto_send_id).unwrap_or(false));
    let pending_names: Vec<String> = state
        .drafts
        .get(cloud_key)
        .map(|d| {
            d.attachments
                .iter()
                .filter(|p| !p.filename.trim().is_empty())
                .map(|p| p.filename.clone())
                .collect()
        })
        .unwrap_or_default();
    let pending_count = pending_names.len();
    if pending_count == 0 && !auto_armed {
        return;
    }

    if auto_armed && pending_count == 0 {
        Frame::new()
            .fill(pal.card_bg)
            .corner_radius(CornerRadius::same(10))
            .stroke(Stroke::new(1.0, pal.border))
            .inner_margin(Margin::symmetric(14, 8))
            .show(ui, |ui| {
                ui.horizontal(|ui| {
                    ui.label(
                        RichText::new(tr(
                            &lang,
                            "Đang mở hộp thoại chọn tệp để tải lên ngay...",
                        ))
                        .size(theme::scaled_size(12.5))
                        .color(pal.text_secondary),
                    );
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        if secondary_button(ui, pal, tr(&lang, "Hủy chờ")).clicked() {
                            ui.ctx().data_mut(|d| {
                                d.insert_temp(auto_send_id, false);
                                d.insert_temp(armed_global_id, false);
                                d.insert_temp(prev_pending_id, 0usize);
                            });
                        }
                    });
                });
            });
        ui.add_space(10.0);
        return;
    }

    Frame::new()
        .fill(pal.selected_bg)
        .corner_radius(CornerRadius::same(10))
        .stroke(Stroke::new(1.0, pal.accent_blue))
        .inner_margin(Margin::symmetric(14, 10))
        .show(ui, |ui| {
            ui.horizontal(|ui| {
                let preview = if pending_names.is_empty() {
                    format!(
                        "{pending_count} {}",
                        tr(&lang, "tệp đã chọn sẵn sàng tải lên Cloud")
                    )
                } else if pending_names.len() <= 2 {
                    format!(
                        "{pending_count} {}: {}",
                        tr(&lang, "tệp sẵn sàng tải lên"),
                        pending_names.join(", ")
                    )
                } else {
                    format!(
                        "{pending_count} {}: {}, {} (+{})",
                        tr(&lang, "tệp sẵn sàng tải lên"),
                        pending_names[0],
                        pending_names[1],
                        pending_names.len() - 2
                    )
                };
                ui.label(theme::semibold(preview, 13.5, pal.text_primary));
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    if secondary_button(ui, pal, tr(&lang, "Xóa")).clicked()
                        && let Some(draft) = state.drafts.get_mut(cloud_key)
                    {
                        draft.attachments.clear();
                    }
                    if primary_button(ui, pal, tr(&lang, "Tải lên ngay")).clicked()
                        && let Some(draft) = state.drafts.get_mut(cloud_key)
                    {
                        let note_id = egui::Id::unique(("cloud_quick_note", &cloud_key.thread_id));
                        let trimmed_note = ui
                            .ctx()
                            .data(|d| d.get_temp::<String>(note_id).unwrap_or_default())
                            .trim()
                            .to_string();
                        if !trimmed_note.is_empty() {
                            ui.ctx().data_mut(|d| d.insert_temp(note_id, String::new()));
                        }
                        let attachments = std::mem::take(&mut draft.attachments);
                        runtime.send(UiCommand::SendMessage {
                            thread: cloud_key.clone(),
                            text: trimmed_note,
                            mentions: Vec::new(),
                            reply_to: Box::new(None),
                            attachments,
                            urgency: 0,
                            styles: Vec::new(),
                            parsed_link: Box::new(None),
                        });
                    }
                });
            });
        });
    ui.add_space(12.0);
}

fn draw_cloud_quick_note_bar(
    ui: &mut egui::Ui,
    state: &mut AppState,
    runtime: &RuntimeHandle,
    pal: &ZaloPalette,
    cloud_key: &ThreadKey,
) {
    let lang = state.settings.ui_language.clone();
    let note_id = egui::Id::unique(("cloud_quick_note", &cloud_key.thread_id));
    let mut note_text = ui
        .ctx()
        .data(|d| d.get_temp::<String>(note_id).unwrap_or_default());

    Frame::new()
        .fill(pal.card_bg)
        .corner_radius(CornerRadius::same(10))
        .stroke(Stroke::new(1.0, pal.border))
        .inner_margin(Margin::symmetric(12, 8))
        .show(ui, |ui| {
            ui.horizontal(|ui| {
                let (ic_r, _) = ui.allocate_exact_size(Vec2::splat(20.0), Sense::hover());
                icons::paint_icon(
                    ui.painter(),
                    ic_r.center(),
                    15.0,
                    IconKind::Note,
                    pal.accent_blue,
                );
                let input_w = (ui.available_width() - 88.0).max(120.0);
                let resp = ui.add_sized(
                    Vec2::new(input_w, 28.0),
                    TextEdit::singleline(&mut note_text)
                        .frame(Frame::NONE)
                        .hint_text(tr(&lang, "Ghi chú nhanh vào Cloud...")),
                );
                let enter_save = (resp.lost_focus() || resp.has_focus())
                    && ui.input(|i| i.key_pressed(Key::Enter) && !i.modifiers.shift);
                let can_save = !note_text.trim().is_empty();
                let mut do_save = enter_save && can_save;
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    if theme::action_button(
                        ui,
                        can_save,
                        Button::new(theme::semibold(
                            tr(&lang, "Lưu"),
                            13.0,
                            if can_save {
                                Color32::WHITE
                            } else {
                                pal.text_muted
                            },
                        ))
                        .fill(if can_save {
                            pal.primary_btn_bg
                        } else {
                            pal.input_bg
                        })
                        .corner_radius(CornerRadius::same(8))
                        .min_size(Vec2::new(68.0, 28.0)),
                    )
                    .clicked()
                    {
                        do_save = true;
                    }
                });
                if do_save {
                    let trimmed = note_text.trim().to_string();
                    let attachments = state
                        .drafts
                        .get_mut(cloud_key)
                        .map(|draft| std::mem::take(&mut draft.attachments))
                        .unwrap_or_default();
                    runtime.send(UiCommand::SendMessage {
                        thread: cloud_key.clone(),
                        text: trimmed,
                        mentions: Vec::new(),
                        reply_to: Box::new(None),
                        attachments,
                        urgency: 0,
                        styles: Vec::new(),
                        parsed_link: Box::new(None),
                    });
                    state.show_toast(tr(&lang, "Đã lưu ghi chú vào Cloud"), false);
                    note_text.clear();
                }
            });
        });

    ui.ctx().data_mut(|d| d.insert_temp(note_id, note_text));
    ui.add_space(12.0);
}

fn draw_cloud_filter_bar(
    ui: &mut egui::Ui,
    state: &mut AppState,
    pal: &ZaloPalette,
    cloud_uid: &str,
) {
    let lang = state.settings.ui_language.clone();
    let active_tab = cloud_active_tab(ui, state, cloud_uid);
    ui.horizontal_wrapped(|ui| {
        ui.spacing_mut().item_spacing = egui::vec2(8.0, 8.0);
        for (tab, label) in [
            (CloudWorkspaceTab::All, "Tất cả"),
            (CloudWorkspaceTab::Media, "Ảnh & Video"),
            (CloudWorkspaceTab::Files, "Tệp"),
            (CloudWorkspaceTab::Links, "Liên kết"),
            (CloudWorkspaceTab::Voice, "Thoại"),
            (CloudWorkspaceTab::Notes, "Văn bản"),
        ] {
            let active = active_tab == tab;
            if filter_chip(ui, pal, tr(&lang, label), None, active).clicked() {
                set_cloud_active_tab(ui, state, cloud_uid, tab);
            }
        }

        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
            Frame::new()
                .fill(pal.input_bg)
                .corner_radius(CornerRadius::same(16))
                .stroke(Stroke::new(1.0, pal.border))
                .inner_margin(Margin::symmetric(10, 4))
                .show(ui, |ui| {
                    ui.set_width(240.0);
                    ui.horizontal(|ui| {
                        let (ic_r, _) = ui.allocate_exact_size(Vec2::splat(16.0), Sense::hover());
                        icons::paint_icon(
                            ui.painter(),
                            ic_r.center(),
                            13.5,
                            IconKind::Search,
                            pal.text_muted,
                        );
                        let reserve = if state.cloud_search.is_empty() { 0.0 } else { 26.0 };
                        let edit_w = (ui.available_width() - reserve).max(60.0);
                        ui.add_sized(
                            Vec2::new(edit_w, 24.0),
                            TextEdit::singleline(&mut state.cloud_search)
                                .frame(Frame::NONE)
                                .hint_text(tr(&lang, "Tìm kiếm trong Cloud...")),
                        );
                        if !state.cloud_search.is_empty()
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
                            state.cloud_search.clear();
                        }
                    });
                });
        });
    });
}

fn find_cloud_message(state: &AppState, map_key: &str, msg_id: Option<&str>) -> Option<DbMessage> {
    let id = msg_id?.trim();
    if id.is_empty() {
        return None;
    }
    state.messages_by_thread.get(map_key)?.iter().find(|m| {
        m.msg_id == id || m.cli_msg_id == id
    }).cloned()
}

fn cloud_date_group_label(ts_ms: i64, lang: &str) -> String {
    if ts_ms <= 0 {
        return tr(lang, "Khác").to_string();
    }
    let norm = normalize_todo_ts_ms(ts_ms);
    let Some(dt) = Local.timestamp_millis_opt(norm).single() else {
        return tr(lang, "Khác").to_string();
    };
    let date = dt.date_naive();
    let today = Local::now().date_naive();
    if date == today {
        tr(lang, "Hôm nay").to_string()
    } else if date == today - Duration::days(1) {
        tr(lang, "Hôm qua").to_string()
    } else {
        format!("{} {:02}/{}", tr(lang, "Tháng"), date.month(), date.year())
    }
}

fn cloud_msg_tag_key(msg: &DbMessage) -> Option<&str> {
    if !msg.msg_id.trim().is_empty() {
        Some(msg.msg_id.trim())
    } else if !msg.cli_msg_id.trim().is_empty() {
        Some(msg.cli_msg_id.trim())
    } else {
        None
    }
}

fn cloud_item_tag<'a>(
    state: &'a AppState,
    msg_id: Option<&str>,
    store_item_id: Option<&str>,
) -> Option<&'a str> {
    if let Some(mid) = msg_id.map(str::trim).filter(|s| !s.is_empty())
        && let Some(tag) = state.cloud_message_tags.get(mid)
    {
        return Some(tag.as_str());
    }
    if let Some(iid) = store_item_id.map(str::trim).filter(|s| !s.is_empty())
        && let Some(tag) = state.media_store_tags.get(iid)
    {
        return Some(tag.as_str());
    }
    if let Some(mid) = msg_id.map(str::trim).filter(|s| !s.is_empty())
        && let Some(tag) = state.media_store_tags.get(mid)
    {
        return Some(tag.as_str());
    }
    None
}

fn cloud_tag_is_used(state: &AppState, tag: &str) -> bool {
    state.cloud_message_tags.values().any(|t| t == tag)
        || state.media_store_tags.values().any(|t| t == tag)
}

fn cloud_matches_tag_filter(
    state: &AppState,
    msg_id: Option<&str>,
    store_item_id: Option<&str>,
    tag_filter: Option<&str>,
) -> bool {
    let Some(target_tag) = tag_filter else {
        return true;
    };
    cloud_item_tag(state, msg_id, store_item_id) == Some(target_tag)
}

fn draw_cloud_tag_menu_content(
    ui: &mut egui::Ui,
    state: &mut AppState,
    runtime: &RuntimeHandle,
    pal: &ZaloPalette,
    cloud_key: &ThreadKey,
    msg_ids: &[String],
    current_tag: Option<&str>,
) {
    let lang = state.settings.ui_language.clone();
    let draft_id = ui.make_persistent_id(("cloud_new_tag_draft", cloud_key.thread_id.as_str()));
    let mut new_tag = ui
        .ctx()
        .data(|d| d.get_temp::<String>(draft_id).unwrap_or_default());

    let tags = state.cloud_custom_tags.clone();
    for tag in &tags {
        let active = current_tag == Some(tag.as_str());
        let used = cloud_tag_is_used(state, tag);
        if used {
            if right_drawer::menu_check_row(ui, pal, tag, active).clicked() {
                let next_tag = if active { String::new() } else { tag.clone() };
                for mid in msg_ids {
                    runtime.send(UiCommand::SetCloudMessageTag {
                        thread: cloud_key.clone(),
                        msg_id: mid.clone(),
                        tag: next_tag.clone(),
                    });
                }
                ui.close();
            }
        } else {
            ui.horizontal(|ui| {
                ui.spacing_mut().item_spacing.x = 4.0;
                let row_w = (ui.available_width() - 26.0).max(120.0);
                let clicked_tag = ui
                    .allocate_ui_with_layout(
                        Vec2::new(row_w, 28.0),
                        Layout::left_to_right(Align::Center),
                        |ui| right_drawer::menu_check_row(ui, pal, tag, active).clicked(),
                    )
                    .inner;
                if clicked_tag {
                    let next_tag = if active { String::new() } else { tag.clone() };
                    for mid in msg_ids {
                        runtime.send(UiCommand::SetCloudMessageTag {
                            thread: cloud_key.clone(),
                            msg_id: mid.clone(),
                            tag: next_tag.clone(),
                        });
                    }
                    ui.close();
                }
                if icons::icon_button(
                    ui,
                    Vec2::splat(22.0),
                    11.5,
                    IconKind::Trash,
                    pal.danger_red,
                    Color32::TRANSPARENT,
                    pal.hover_bg,
                    pal.selected_bg,
                    false,
                    5.0,
                    tr(&lang, "Xóa thẻ"),
                )
                .clicked()
                {
                    state.cloud_custom_tags.retain(|t| t != tag);
                    runtime.send(UiCommand::DeleteCloudCustomTag(tag.clone()));
                }
            });
        }
    }
    if current_tag.is_some() {
        ui.separator();
        if ui
            .button(RichText::new(tr(&lang, "Gỡ thẻ")).color(pal.danger_red))
            .clicked()
        {
            for mid in msg_ids {
                runtime.send(UiCommand::SetCloudMessageTag {
                    thread: cloud_key.clone(),
                    msg_id: mid.clone(),
                    tag: String::new(),
                });
            }
            ui.close();
        }
    }
    ui.separator();
    ui.horizontal(|ui| {
        let edit = ui.add_sized(
            Vec2::new(126.0, 26.0),
            TextEdit::singleline(&mut new_tag).hint_text(tr(&lang, "Thẻ mới...")),
        );
        let can_add = !new_tag.trim().is_empty();
        let enter = (edit.lost_focus() || edit.has_focus())
            && ui.input(|i| i.key_pressed(Key::Enter))
            && can_add;
        if (theme::action_button(
            ui,
            can_add,
            Button::new(RichText::new(tr(&lang, "Thêm")).size(theme::scaled_size(12.0)))
                .min_size(Vec2::new(48.0, 26.0)),
        )
        .clicked()
            || enter)
            && can_add
        {
            let tag_val = new_tag.trim().to_string();
            for mid in msg_ids {
                runtime.send(UiCommand::SetCloudMessageTag {
                    thread: cloud_key.clone(),
                    msg_id: mid.clone(),
                    tag: tag_val.clone(),
                });
            }
            new_tag.clear();
            ui.close();
        }
    });
    ui.ctx().data_mut(|d| d.insert_temp(draft_id, new_tag));
}

fn draw_cloud_item_tag_chip(
    ui: &mut egui::Ui,
    state: &mut AppState,
    runtime: &RuntimeHandle,
    pal: &ZaloPalette,
    cloud_key: &ThreadKey,
    msg_id: Option<&str>,
    store_item_id: Option<&str>,
) {
    let mut target_ids: Vec<String> = Vec::new();
    for candidate in [msg_id, store_item_id].into_iter().flatten() {
        let trimmed = candidate.trim();
        if !trimmed.is_empty() && !target_ids.iter().any(|id| id == trimmed) {
            target_ids.push(trimmed.to_string());
        }
    }
    if target_ids.is_empty() {
        return;
    }
    let lang = state.settings.ui_language.clone();
    let current = cloud_item_tag(state, msg_id, store_item_id).map(str::to_string);
    let label = current.as_deref().unwrap_or(tr(&lang, "+ Thẻ"));
    let resp = ui
        .add(
            Button::new(
                RichText::new(label)
                    .size(theme::scaled_size(11.0))
                    .color(if current.is_some() {
                        pal.accent_blue
                    } else {
                        pal.text_muted
                    }),
            )
            .fill(if current.is_some() {
                pal.selected_bg
            } else {
                pal.input_bg
            })
            .stroke(Stroke::new(1.0, pal.border))
            .corner_radius(CornerRadius::same(10))
            .min_size(Vec2::new(42.0, 22.0)),
        )
        .on_hover_cursor(CursorIcon::PointingHand);
    Popup::menu(&resp).width(220.0).show(|ui| {
        draw_cloud_tag_menu_content(
            ui,
            state,
            runtime,
            pal,
            cloud_key,
            &target_ids,
            current.as_deref(),
        );
    });
}

fn collect_cloud_notes(state: &mut AppState, map_key: &str, query: &str) -> Vec<DbMessage> {
    let candidates: Vec<DbMessage> = state
        .messages_by_thread
        .get(map_key)
        .map(|msgs| {
            msgs.iter()
                .filter(|m| {
                    if m.is_recalled
                        || m.is_deleted
                        || m.msg_type == "chat.undo"
                        || m.msg_type.starts_with("event")
                    {
                        return false;
                    }
                    let text = m.content_text.trim();
                    !text.is_empty() && (query.is_empty() || fold_vietnamese(text).contains(query))
                })
                .cloned()
                .collect()
        })
        .unwrap_or_default();
    let mut notes: Vec<DbMessage> = candidates
        .into_iter()
        .filter(|m| state.cached_parsed_attachment(m).kind == AttachmentRenderKind::Text)
        .collect();
    notes.sort_by_key(|m| std::cmp::Reverse(m.ts));
    notes
}

fn open_forward_cloud_msg(state: &mut AppState, msg: DbMessage) {
    state.modal = ModalKind::ForwardMessage {
        msg,
        search: String::new(),
        selected_targets: Vec::new(),
        comment: String::new(),
    };
}

fn open_delete_cloud_msg(state: &mut AppState, cloud_key: &ThreadKey, msg: DbMessage) {
    state.modal = ModalKind::Confirm(ConfirmAction::DeleteBatch {
        thread: cloud_key.clone(),
        msgs: vec![msg],
        only_me: true,
    });
}

#[allow(clippy::too_many_arguments)]
fn draw_cloud_summary_and_batch_bar(
    ui: &mut egui::Ui,
    state: &mut AppState,
    runtime: &RuntimeHandle,
    pal: &ZaloPalette,
    cloud_key: &ThreadKey,
    map_key: &str,
    media_count: usize,
    file_count: usize,
    total_file_bytes: u64,
    link_count: usize,
    voice_count: usize,
    note_count: usize,
    batch_mode: &mut bool,
    selected_ids: &mut HashSet<String>,
    tag_filter: &mut Option<String>,
) {
    let lang = state.settings.ui_language.clone();
    let total_items = media_count + file_count + link_count + voice_count + note_count;
    Frame::new()
        .fill(pal.card_bg)
        .corner_radius(CornerRadius::same(10))
        .stroke(Stroke::new(1.0, pal.border))
        .inner_margin(Margin::symmetric(12, 10))
        .show(ui, |ui| {
            ui.horizontal_wrapped(|ui| {
                ui.spacing_mut().item_spacing = egui::vec2(8.0, 6.0);
                let size_text = if total_file_bytes > 0 {
                    format!(
                        " · {}: {}",
                        tr(&lang, "Dung lượng tệp"),
                        format_file_size(total_file_bytes)
                    )
                } else {
                    String::new()
                };
                ui.label(
                    RichText::new(format!(
                        "{total_items} {} ({media_count} {} · {file_count} {} · {link_count} {} · {voice_count} {} · {note_count} {}{size_text})",
                        tr(&lang, "mục"),
                        tr(&lang, "ảnh/video"),
                        tr(&lang, "tệp"),
                        tr(&lang, "liên kết"),
                        tr(&lang, "thoại"),
                        tr(&lang, "văn bản"),
                    ))
                    .size(theme::scaled_size(12.0))
                    .color(pal.text_secondary),
                );
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    if secondary_button(ui, pal, tr(&lang, "Xuất lịch sử")).clicked() {
                        runtime.send(UiCommand::ExportThreadMessagesJson {
                            thread: cloud_key.clone(),
                        });
                    }
                    let batch_lbl = if *batch_mode {
                        tr(&lang, "Xong")
                    } else {
                        tr(&lang, "Chọn nhiều")
                    };
                    if filter_chip(ui, pal, batch_lbl, None, *batch_mode).clicked() {
                        *batch_mode = !*batch_mode;
                        if !*batch_mode {
                            selected_ids.clear();
                        }
                    }
                });
            });

            if let Some(ref tf) = *tag_filter
                && !state.cloud_custom_tags.iter().any(|t| t == tf)
            {
                *tag_filter = None;
            }
            if !state.cloud_custom_tags.is_empty() {
                ui.add_space(6.0);
                ui.horizontal_wrapped(|ui| {
                    ui.spacing_mut().item_spacing = egui::vec2(6.0, 4.0);
                    ui.label(
                        RichText::new(tr(&lang, "Thẻ:"))
                            .size(theme::scaled_size(11.5))
                            .color(pal.text_muted),
                    );
                    if filter_chip(ui, pal, tr(&lang, "Tất cả"), None, tag_filter.is_none()).clicked() {
                        *tag_filter = None;
                    }
                    for tag in state.cloud_custom_tags.clone() {
                        let active = tag_filter.as_deref() == Some(tag.as_str());
                        let used = cloud_tag_is_used(state, &tag);
                        let chip_resp = filter_chip(ui, pal, &tag, None, active);
                        if chip_resp.clicked() {
                            *tag_filter = if active { None } else { Some(tag.clone()) };
                        }
                        if !used {
                            chip_resp.context_menu(|ui| {
                                if ui
                                    .button(RichText::new(tr(&lang, "Xóa thẻ")).color(pal.danger_red))
                                    .clicked()
                                {
                                    if tag_filter.as_deref() == Some(tag.as_str()) {
                                        *tag_filter = None;
                                    }
                                    state.cloud_custom_tags.retain(|t| t != &tag);
                                    runtime.send(UiCommand::DeleteCloudCustomTag(tag.clone()));
                                    ui.close();
                                }
                            });
                        }
                    }
                });
            }
        });
    ui.add_space(8.0);

    if *batch_mode {
        let mut selected_msgs: Vec<DbMessage> = Vec::new();
        let mut matched_msg_keys: HashSet<String> = HashSet::new();
        for src in [
            state.messages_by_thread.get(map_key),
            state.voice_items_by_thread.get(map_key),
        ]
        .into_iter()
        .flatten()
        {
            for m in src {
                if m.is_deleted || m.is_recalled {
                    continue;
                }
                let matches = (!m.msg_id.is_empty() && selected_ids.contains(&m.msg_id))
                    || (!m.cli_msg_id.is_empty() && selected_ids.contains(&m.cli_msg_id));
                if !matches {
                    continue;
                }
                let dedup = if !m.msg_id.is_empty() {
                    m.msg_id.clone()
                } else {
                    m.cli_msg_id.clone()
                };
                if !dedup.is_empty() && matched_msg_keys.insert(dedup) {
                    if !m.msg_id.is_empty() {
                        matched_msg_keys.insert(m.msg_id.clone());
                    }
                    if !m.cli_msg_id.is_empty() {
                        matched_msg_keys.insert(m.cli_msg_id.clone());
                    }
                    selected_msgs.push(m.clone());
                }
            }
        }
        let selected_store_items: Vec<DbMediaStoreItem> = state
            .media_store_by_thread
            .get(map_key)
            .map(|items| {
                let mut seen_store = HashSet::new();
                items
                    .iter()
                    .filter(|it| {
                        let iid = it.item_id.trim();
                        !iid.is_empty()
                            && selected_ids.contains(iid)
                            && !matched_msg_keys.contains(iid)
                            && seen_store.insert(iid.to_string())
                    })
                    .cloned()
                    .collect()
            })
            .unwrap_or_default();
        let mut forward_msgs = selected_msgs.clone();
        for st_item in &selected_store_items {
            forward_msgs.push(store_item_to_forward_msg(cloud_key, st_item));
        }
        let store_delete_pairs: Vec<(String, String)> = selected_store_items
            .iter()
            .map(|it| {
                (
                    normalize_cloud_delete_media_type(&it.media_type, "media"),
                    it.item_id.trim().to_string(),
                )
            })
            .collect();
        let count = selected_ids.len();
        Frame::new()
            .fill(pal.selected_bg)
            .corner_radius(CornerRadius::same(10))
            .stroke(Stroke::new(1.0, pal.accent_blue.gamma_multiply(0.45)))
            .inner_margin(Margin::symmetric(12, 8))
            .show(ui, |ui| {
                ui.horizontal_wrapped(|ui| {
                    ui.spacing_mut().item_spacing = egui::vec2(8.0, 6.0);
                    ui.label(theme::semibold(
                        format!("{count} {}", tr(&lang, "mục đã chọn")),
                        12.5,
                        pal.accent_blue,
                    ));
                    let has_forward = !forward_msgs.is_empty();
                    if theme::action_button(
                        ui,
                        has_forward,
                        Button::new(
                            RichText::new(tr(&lang, "Chuyển tiếp"))
                                .size(theme::scaled_size(12.5))
                                .color(if has_forward {
                                    pal.text_primary
                                } else {
                                    pal.text_muted
                                }),
                        )
                        .fill(pal.card_bg)
                        .stroke(Stroke::new(1.0, pal.border))
                        .corner_radius(CornerRadius::same(8))
                        .min_size(Vec2::new(82.0, 28.0)),
                    )
                    .clicked()
                    {
                        state.modal = ModalKind::ForwardMessages {
                            msgs: forward_msgs,
                            search: String::new(),
                            selected_targets: Vec::new(),
                            comment: String::new(),
                        };
                    }
                    let id_vec: Vec<String> = selected_ids.iter().cloned().collect();
                    let tag_btn = theme::action_button(
                        ui,
                        !id_vec.is_empty(),
                        Button::new(
                            RichText::new(tr(&lang, "Gắn thẻ"))
                                .size(theme::scaled_size(12.5))
                                .color(if !id_vec.is_empty() {
                                    pal.text_primary
                                } else {
                                    pal.text_muted
                                }),
                        )
                        .fill(pal.card_bg)
                        .stroke(Stroke::new(1.0, pal.border))
                        .corner_radius(CornerRadius::same(8))
                        .min_size(Vec2::new(72.0, 28.0)),
                    );
                    Popup::menu(&tag_btn).width(220.0).show(|ui| {
                        draw_cloud_tag_menu_content(
                            ui,
                            state,
                            runtime,
                            pal,
                            cloud_key,
                            &id_vec,
                            None,
                        );
                    });
                    if secondary_button(ui, pal, tr(&lang, "Xuất")).clicked() {
                        if selected_ids.is_empty() {
                            runtime.send(UiCommand::ExportThreadMessagesJson {
                                thread: cloud_key.clone(),
                            });
                        } else {
                            spawn_cloud_selected_export_dialog(
                                ui.ctx(),
                                cloud_key,
                                &selected_msgs,
                                &selected_store_items,
                                &lang,
                            );
                        }
                    }
                    let has_delete = !selected_msgs.is_empty() || !store_delete_pairs.is_empty();
                    if theme::action_button(
                        ui,
                        has_delete,
                        Button::new(theme::semibold(
                            tr(&lang, "Xóa"),
                            12.5,
                            if has_delete {
                                Color32::WHITE
                            } else {
                                pal.text_muted
                            },
                        ))
                        .fill(if has_delete {
                            pal.danger_btn_bg
                        } else {
                            pal.input_bg
                        })
                        .corner_radius(CornerRadius::same(8))
                        .min_size(Vec2::new(64.0, 28.0)),
                    )
                    .clicked()
                    {
                        let total_del = selected_msgs.len() + store_delete_pairs.len();
                        let label = format!("{total_del} {}", tr(&lang, "mục đã chọn"));
                        request_cloud_batch_delete(
                            ui,
                            cloud_key.thread_id.as_str(),
                            label,
                            selected_msgs,
                            store_delete_pairs,
                        );
                    }
                    if secondary_button(ui, pal, tr(&lang, "Hủy chọn")).clicked() {
                        selected_ids.clear();
                    }
                });
            });
        ui.add_space(10.0);
    }
}

fn draw_cloud_content(
    ui: &mut egui::Ui,
    state: &mut AppState,
    runtime: &RuntimeHandle,
    pal: &ZaloPalette,
    cloud_key: &ThreadKey,
    map_key: &str,
) {
    let query = fold_vietnamese(state.cloud_search.trim());
    let shared_arc = right_drawer::collect_thread_shared_items_cached(ui.ctx(), state, cloud_key);
    let voice_arc = right_drawer::collect_thread_voice_items_cached(ui.ctx(), state, cloud_key);
    let all_notes = collect_cloud_notes(state, map_key, &query);

    let batch_id = egui::Id::unique(("cloud_batch_mode", cloud_key.thread_id.as_str()));
    let sel_id = egui::Id::unique(("cloud_batch_selected", cloud_key.thread_id.as_str()));
    let tag_filter_id = ui.make_persistent_id(("cloud_tag_filter", cloud_key.thread_id.as_str()));
    let mut batch_mode = ui.ctx().data(|d| d.get_temp::<bool>(batch_id).unwrap_or(false));
    let mut selected_ids = ui
        .ctx()
        .data(|d| d.get_temp::<HashSet<String>>(sel_id).unwrap_or_default());
    let mut tag_filter = ui
        .ctx()
        .data(|d| d.get_temp::<Option<String>>(tag_filter_id).flatten());

    let total_file_bytes: u64 = shared_arc.1.iter().map(|f| f.size).sum();

    let media: Vec<_> = shared_arc
        .0
        .iter()
        .filter(|m| {
            (query.is_empty() || fold_vietnamese(&m.title).contains(&query))
                && cloud_matches_tag_filter(
                    state,
                    m.msg_id.as_deref(),
                    m.store_item_id.as_deref(),
                    tag_filter.as_deref(),
                )
        })
        .cloned()
        .collect();
    let files: Vec<_> = shared_arc
        .1
        .iter()
        .filter(|f| {
            (query.is_empty() || fold_vietnamese(&f.name).contains(&query))
                && cloud_matches_tag_filter(
                    state,
                    f.msg_id.as_deref(),
                    f.store_item_id.as_deref(),
                    tag_filter.as_deref(),
                )
        })
        .cloned()
        .collect();
    let links: Vec<_> = shared_arc
        .2
        .iter()
        .filter(|l| {
            (query.is_empty()
                || fold_vietnamese(&l.title).contains(&query)
                || fold_vietnamese(&l.url).contains(&query))
                && cloud_matches_tag_filter(
                    state,
                    l.msg_id.as_deref(),
                    l.store_item_id.as_deref(),
                    tag_filter.as_deref(),
                )
        })
        .cloned()
        .collect();
    let notes: Vec<_> = all_notes
        .into_iter()
        .filter(|n| {
            cloud_matches_tag_filter(state, cloud_msg_tag_key(n), None, tag_filter.as_deref())
        })
        .collect();
    let voice_items: Vec<_> = voice_arc
        .iter()
        .filter(|msg| {
            (query.is_empty()
                || fold_vietnamese(&format_short_time(msg.ts)).contains(&query)
                || fold_vietnamese("tin nhan thoai").contains(&query))
                && cloud_matches_tag_filter(
                    state,
                    cloud_msg_tag_key(msg),
                    None,
                    tag_filter.as_deref(),
                )
        })
        .cloned()
        .collect();

    draw_cloud_summary_and_batch_bar(
        ui,
        state,
        runtime,
        pal,
        cloud_key,
        map_key,
        media.len(),
        files.len(),
        total_file_bytes,
        links.len(),
        voice_items.len(),
        notes.len(),
        &mut batch_mode,
        &mut selected_ids,
        &mut tag_filter,
    );

    let lang = state.settings.ui_language.clone();
    let active_tab = cloud_active_tab(ui, state, &cloud_key.thread_id);
    let show_media = matches!(active_tab, CloudWorkspaceTab::All | CloudWorkspaceTab::Media);
    let show_files = matches!(active_tab, CloudWorkspaceTab::All | CloudWorkspaceTab::Files);
    let show_links = matches!(active_tab, CloudWorkspaceTab::All | CloudWorkspaceTab::Links);
    let show_voice = matches!(active_tab, CloudWorkspaceTab::All | CloudWorkspaceTab::Voice);
    let show_notes = matches!(active_tab, CloudWorkspaceTab::All | CloudWorkspaceTab::Notes);

    let mut rendered_any = false;

    if show_media && !media.is_empty() {
        rendered_any = true;
        ui.label(theme::semibold(
            format!("{} ({})", tr(&lang, "Ảnh & Video"), media.len()),
            14.5,
            pal.text_primary,
        ));
        ui.add_space(8.0);

        let gallery_items: Vec<LightboxGalleryItem> = media
            .iter()
            .filter(|m| !m.full_url.is_empty())
            .map(|m| LightboxGalleryItem {
                url: m.full_url.clone(),
                title: m.title.clone(),
                msg_id: m.msg_id.clone(),
                is_video: m.is_video,
                sender_name: if m.uid_from.is_empty() {
                    String::new()
                } else if m.uid_from == state.self_uid {
                    tr(&lang, "Bạn").to_string()
                } else {
                    state.user_display_label(&m.uid_from, &m.uid_from)
                },
                ts: m.ts,
                caption: String::new(),
            })
            .collect();

        let avail_w = ui.available_width().max(200.0);
        let gap = 10.0;
        let cols = ((avail_w + gap) / 140.0).floor().clamp(2.0, 6.0) as usize;
        let tile_w = ((avail_w - gap * (cols as f32 - 1.0)) / cols as f32).floor();

        let mut grouped_indices: Vec<(String, Vec<usize>)> = Vec::new();
        for (idx, item) in media.iter().enumerate() {
            let lbl = cloud_date_group_label(item.ts, &lang);
            if let Some(last) = grouped_indices.last_mut()
                && last.0 == lbl
            {
                last.1.push(idx);
            } else {
                grouped_indices.push((lbl, vec![idx]));
            }
        }

        for (grp_label, indices) in grouped_indices {
            ui.label(theme::semibold(&grp_label, 12.0, pal.text_muted));
            ui.add_space(4.0);
            for row in indices.chunks(cols) {
                ui.horizontal(|ui| {
                    ui.spacing_mut().item_spacing.x = gap;
                    for &item_idx in row {
                        let item = &media[item_idx];
                        let (tile_rect, resp) =
                            ui.allocate_exact_size(Vec2::splat(tile_w), Sense::click());
                        let matched_msg = find_cloud_message(state, map_key, item.msg_id.as_deref());
                        let store_item = if matched_msg.is_none() {
                            find_cloud_store_item(
                                state,
                                map_key,
                                &item.full_url,
                                item.msg_id.as_deref(),
                                "media",
                            )
                        } else {
                            None
                        };
                        let mut overlay_action_clicked = false;
                        let is_selected = item
                            .msg_id
                            .as_deref()
                            .is_some_and(|mid| selected_ids.contains(mid));
                        if ui.is_rect_visible(tile_rect) {
                            ui.painter().rect_filled(
                                tile_rect,
                                CornerRadius::same(8),
                                pal.input_bg,
                            );
                            let img_url = if item.thumb_url.is_empty() {
                                &item.full_url
                            } else {
                                &item.thumb_url
                            };
                            let key = avatar::image_key_for_url("msg_img", img_url);
                            let _ = avatar::ensure_image_texture(state, runtime, &key, img_url);
                            if let Some(tex) = state.textures.get(&key) {
                                let uv = avatar::square_center_uv(tex.size_vec2());
                                ui.painter().image(
                                    tex.id(),
                                    tile_rect.shrink(1.0),
                                    uv,
                                    Color32::WHITE,
                                );
                            } else {
                                icons::paint_icon(
                                    ui.painter(),
                                    tile_rect.center(),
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
                                    tile_rect.center(),
                                    16.0,
                                    Color32::from_black_alpha(150),
                                );
                                icons::paint_icon(
                                    ui.painter(),
                                    tile_rect.center(),
                                    15.0,
                                    IconKind::Play,
                                    Color32::WHITE,
                                );
                                let dur = right_drawer::format_media_duration(item.duration);
                                if !dur.is_empty() {
                                    let badge_rect = Rect::from_min_max(
                                        Pos2::new(tile_rect.left() + 6.0, tile_rect.bottom() - 22.0),
                                        Pos2::new(tile_rect.right() - 6.0, tile_rect.bottom() - 6.0),
                                    );
                                    ui.painter().text(
                                        badge_rect.right_bottom(),
                                        Align2::RIGHT_BOTTOM,
                                        dur,
                                        FontId::proportional(theme::scaled_size(11.0)),
                                        Color32::WHITE,
                                    );
                                }
                            }
                            let tile_hovered = resp.hovered() || ui.rect_contains_pointer(tile_rect);
                            if let Some(tag) = cloud_item_tag(
                                state,
                                item.msg_id.as_deref(),
                                item.store_item_id.as_deref(),
                            ) {
                                let pill_r = Rect::from_min_size(
                                    Pos2::new(tile_rect.left() + 6.0, tile_rect.bottom() - 22.0),
                                    Vec2::new((tile_w * 0.58).max(36.0), 16.0),
                                );
                                ui.painter().rect_filled(
                                    pill_r,
                                    CornerRadius::same(4),
                                    Color32::from_black_alpha(170),
                                );
                                ui.painter().text(
                                    pill_r.center(),
                                    Align2::CENTER_CENTER,
                                    tag,
                                    FontId::proportional(theme::scaled_size(10.0)),
                                    Color32::WHITE,
                                );
                            }
                            ui.painter().rect_stroke(
                                tile_rect,
                                CornerRadius::same(8),
                                Stroke::new(
                                    if is_selected || tile_hovered { 2.0 } else { 1.0 },
                                    if is_selected || tile_hovered {
                                        pal.accent_blue
                                    } else {
                                        pal.border
                                    },
                                ),
                                StrokeKind::Inside,
                            );
                            if batch_mode && let Some(ref mid) = item.msg_id {
                                let cb_rect = Rect::from_min_size(
                                    Pos2::new(tile_rect.left() + 6.0, tile_rect.top() + 6.0),
                                    Vec2::splat(20.0),
                                );
                                ui.painter().rect(
                                    cb_rect,
                                    CornerRadius::same(5),
                                    if is_selected {
                                        pal.primary_btn_bg
                                    } else {
                                        Color32::from_black_alpha(150)
                                    },
                                    Stroke::new(1.2, Color32::WHITE),
                                    StrokeKind::Inside,
                                );
                                if is_selected {
                                    icons::paint_icon(
                                        ui.painter(),
                                        cb_rect.center(),
                                        12.0,
                                        IconKind::Check,
                                        Color32::WHITE,
                                    );
                                }
                                let _ = mid;
                            } else if (matched_msg.is_some() || store_item.is_some())
                                && tile_hovered
                            {
                                let overlay_w = if matched_msg.is_some() { 50.0 } else { 24.0 };
                                let act_rect = Rect::from_min_size(
                                    Pos2::new(
                                        tile_rect.right() - overlay_w - 6.0,
                                        tile_rect.top() + 6.0,
                                    ),
                                    Vec2::new(overlay_w, 24.0),
                                );
                                let mut act_ui = ui.new_child(
                                    UiBuilder::new()
                                        .max_rect(act_rect)
                                        .layout(Layout::right_to_left(Align::Center)),
                                );
                                act_ui.spacing_mut().item_spacing.x = 2.0;
                                if icons::icon_button(
                                    &mut act_ui,
                                    Vec2::splat(24.0),
                                    11.5,
                                    IconKind::Trash,
                                    Color32::WHITE,
                                    Color32::from_black_alpha(155),
                                    pal.danger_btn_bg,
                                    pal.danger_btn_bg,
                                    false,
                                    6.0,
                                    tr(&lang, "Xóa"),
                                )
                                .clicked()
                                {
                                    if let Some(ref msg) = matched_msg {
                                        open_delete_cloud_msg(state, cloud_key, msg.clone());
                                    } else if let Some((ref mt, ref iid)) = store_item {
                                        let label = if item.title.trim().is_empty() {
                                            tr(&lang, "mục đã chọn").to_string()
                                        } else {
                                            item.title.clone()
                                        };
                                        request_cloud_store_delete(
                                            ui,
                                            cloud_key.thread_id.as_str(),
                                            label,
                                            mt.clone(),
                                            iid.clone(),
                                        );
                                    }
                                    overlay_action_clicked = true;
                                }
                                if let Some(ref msg) = matched_msg
                                    && icons::icon_button(
                                        &mut act_ui,
                                        Vec2::splat(24.0),
                                        11.5,
                                        IconKind::Forward,
                                        Color32::WHITE,
                                        Color32::from_black_alpha(155),
                                        pal.accent_blue,
                                        pal.accent_blue,
                                        false,
                                        6.0,
                                        tr(&lang, "Chuyển tiếp"),
                                    )
                                    .clicked()
                                {
                                    open_forward_cloud_msg(state, msg.clone());
                                    overlay_action_clicked = true;
                                }
                            }
                        }
                        let resp = resp.on_hover_cursor(CursorIcon::PointingHand);
                        if resp.clicked() && !overlay_action_clicked {
                            if batch_mode {
                                if let Some(ref mid) = item.msg_id
                                    && !selected_ids.remove(mid)
                                {
                                    selected_ids.insert(mid.clone());
                                }
                            } else {
                                open_cloud_media_item(
                                    state,
                                    runtime,
                                    cloud_key,
                                    item,
                                    gallery_items.clone(),
                                    &lang,
                                );
                            }
                        }
                        resp.context_menu(|ui| {
                            if ui.button(tr(&lang, "Mở")).clicked() {
                                open_cloud_media_item(
                                    state,
                                    runtime,
                                    cloud_key,
                                    item,
                                    gallery_items.clone(),
                                    &lang,
                                );
                                ui.close();
                            }
                            if ui.button(tr(&lang, "Lưu về máy...")).clicked() {
                                let default_filename = right_drawer::filename_from_url(
                                    &item.full_url,
                                )
                                .unwrap_or_else(|| {
                                    if item.is_video {
                                        "video.mp4".to_string()
                                    } else {
                                        "image.jpg".to_string()
                                    }
                                });
                                runtime.send(UiCommand::PickAndSaveMedia {
                                    url: item.full_url.clone(),
                                    default_filename,
                                });
                                ui.close();
                            }
                            if !item.is_video && ui.button(tr(&lang, "Sao chép ảnh")).clicked() {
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
                                && ui.button(tr(&lang, "Sao chép tệp")).clicked()
                            {
                                let file_name = right_drawer::filename_from_url(&item.full_url)
                                    .unwrap_or_else(|| "video.mp4".to_string());
                                runtime.send(UiCommand::CopyFileToClipboard {
                                    url: item.full_url.clone(),
                                    fallback_urls: Vec::new(),
                                    file_name,
                                    msg_id: item.msg_id.clone(),
                                });
                                ui.close();
                            }
                            let mut tag_ids: Vec<String> = Vec::new();
                            for candidate in [item.msg_id.as_deref(), item.store_item_id.as_deref()]
                                .into_iter()
                                .flatten()
                            {
                                let trimmed = candidate.trim();
                                if !trimmed.is_empty() && !tag_ids.iter().any(|id| id == trimmed) {
                                    tag_ids.push(trimmed.to_string());
                                }
                            }
                            if !tag_ids.is_empty() {
                                let cur = cloud_item_tag(
                                    state,
                                    item.msg_id.as_deref(),
                                    item.store_item_id.as_deref(),
                                )
                                .map(str::to_string);
                                ui.menu_button(tr(&lang, "Gắn thẻ"), |ui| {
                                    draw_cloud_tag_menu_content(
                                        ui,
                                        state,
                                        runtime,
                                        pal,
                                        cloud_key,
                                        &tag_ids,
                                        cur.as_deref(),
                                    );
                                });
                            }
                            if let Some(ref msg) = matched_msg {
                                if ui.button(tr(&lang, "Chuyển tiếp")).clicked() {
                                    open_forward_cloud_msg(state, msg.clone());
                                    ui.close();
                                }
                                if ui.button(tr(&lang, "Xóa khỏi Cloud")).clicked() {
                                    open_delete_cloud_msg(state, cloud_key, msg.clone());
                                    ui.close();
                                }
                            } else if let Some((ref mt, ref iid)) = store_item
                                && ui.button(tr(&lang, "Xóa khỏi Cloud")).clicked()
                            {
                                let label = if item.title.trim().is_empty() {
                                    tr(&lang, "mục đã chọn").to_string()
                                } else {
                                    item.title.clone()
                                };
                                request_cloud_store_delete(
                                    ui,
                                    cloud_key.thread_id.as_str(),
                                    label,
                                    mt.clone(),
                                    iid.clone(),
                                );
                                ui.close();
                            }
                            if item.msg_id.is_some()
                                && ui.button(tr(&lang, "Đi tới tin nhắn")).clicked()
                            {
                                right_drawer::jump_to_thread_message(
                                    state,
                                    runtime,
                                    cloud_key,
                                    item.msg_id.as_deref(),
                                    None,
                                );
                                ui.close();
                            }
                        });
                    }
                });
                ui.add_space(gap);
            }
            ui.add_space(4.0);
        }
        ui.add_space(10.0);
    }

    if show_files && !files.is_empty() {
        rendered_any = true;
        ui.label(theme::semibold(
            format!("{} ({})", tr(&lang, "Tệp"), files.len()),
            14.5,
            pal.text_primary,
        ));
        ui.add_space(8.0);

        let mut last_date_grp: Option<String> = None;
        for (idx, file) in files.iter().enumerate() {
            let grp = cloud_date_group_label(file.ts, &lang);
            if last_date_grp.as_deref() != Some(grp.as_str()) {
                ui.label(theme::semibold(&grp, 12.0, pal.text_muted));
                ui.add_space(4.0);
                last_date_grp = Some(grp);
            }
            ui.push_id(("cloud_file", idx, &file.url), |ui| {
                ui.horizontal(|ui| {
                    if batch_mode && let Some(ref mid) = file.msg_id {
                        let mut sel = selected_ids.contains(mid);
                        if ui.checkbox(&mut sel, "").changed() {
                            if sel {
                                selected_ids.insert(mid.clone());
                            } else {
                                selected_ids.remove(mid);
                            }
                        }
                    }
                    ui.vertical(|ui| {
                        draw_cloud_file_row(ui, state, runtime, pal, cloud_key, file, map_key);
                    });
                });
                ui.add_space(6.0);
            });
        }
        ui.add_space(10.0);
    }

    if show_links && !links.is_empty() {
        rendered_any = true;
        ui.label(theme::semibold(
            format!("{} ({})", tr(&lang, "Liên kết"), links.len()),
            14.5,
            pal.text_primary,
        ));
        ui.add_space(8.0);

        let mut last_date_grp: Option<String> = None;
        for (idx, link) in links.iter().enumerate() {
            let grp = cloud_date_group_label(link.ts, &lang);
            if last_date_grp.as_deref() != Some(grp.as_str()) {
                ui.label(theme::semibold(&grp, 12.0, pal.text_muted));
                ui.add_space(4.0);
                last_date_grp = Some(grp);
            }
            ui.push_id(("cloud_link", idx, &link.url), |ui| {
                ui.horizontal(|ui| {
                    if batch_mode && let Some(ref mid) = link.msg_id {
                        let mut sel = selected_ids.contains(mid);
                        if ui.checkbox(&mut sel, "").changed() {
                            if sel {
                                selected_ids.insert(mid.clone());
                            } else {
                                selected_ids.remove(mid);
                            }
                        }
                    }
                    ui.vertical(|ui| {
                        draw_cloud_link_row(ui, state, runtime, pal, cloud_key, link, map_key);
                    });
                });
                ui.add_space(6.0);
            });
        }
        ui.add_space(10.0);
    }

    if show_voice && !voice_items.is_empty() {
        rendered_any = true;
        ui.label(theme::semibold(
            format!("{} ({})", tr(&lang, "Tin nhắn thoại"), voice_items.len()),
            14.5,
            pal.text_primary,
        ));
        ui.add_space(8.0);
        if batch_mode {
            for (idx, msg) in voice_items.iter().enumerate() {
                let mid_opt = cloud_msg_tag_key(msg).map(str::to_string);
                ui.push_id(("cloud_voice", idx, &msg.cli_msg_id, &msg.msg_id), |ui| {
                    ui.horizontal(|ui| {
                        if let Some(ref mid) = mid_opt {
                            let mut sel = selected_ids.contains(mid);
                            if ui.checkbox(&mut sel, "").changed() {
                                if sel {
                                    selected_ids.insert(mid.clone());
                                } else {
                                    selected_ids.remove(mid);
                                }
                            }
                        }
                        ui.vertical(|ui| {
                            right_drawer::draw_voice_list(
                                ui,
                                state,
                                runtime,
                                pal,
                                cloud_key,
                                std::slice::from_ref(msg),
                                0,
                            );
                        });
                    });
                });
            }
        } else {
            right_drawer::draw_voice_list(ui, state, runtime, pal, cloud_key, &voice_items, 0);
        }
        ui.add_space(10.0);
    }

    if show_notes && !notes.is_empty() {
        rendered_any = true;
        ui.label(theme::semibold(
            format!("{} ({})", tr(&lang, "Văn bản"), notes.len()),
            14.5,
            pal.text_primary,
        ));
        ui.add_space(8.0);

        let mut last_date_grp: Option<String> = None;
        for note in &notes {
            let grp = cloud_date_group_label(note.ts, &lang);
            if last_date_grp.as_deref() != Some(grp.as_str()) {
                ui.label(theme::semibold(&grp, 12.0, pal.text_muted));
                ui.add_space(4.0);
                last_date_grp = Some(grp);
            }
            let mid_opt = cloud_msg_tag_key(note).map(str::to_string);
            ui.push_id(("cloud_note", &note.cli_msg_id, &note.msg_id), |ui| {
                ui.horizontal(|ui| {
                    if batch_mode && let Some(ref mid) = mid_opt {
                        let mut sel = selected_ids.contains(mid);
                        if ui.checkbox(&mut sel, "").changed() {
                            if sel {
                                selected_ids.insert(mid.clone());
                            } else {
                                selected_ids.remove(mid);
                            }
                        }
                    }
                    ui.vertical(|ui| {
                        draw_cloud_note_row(ui, state, runtime, pal, cloud_key, note);
                    });
                });
                ui.add_space(6.0);
            });
        }
    }

    ui.ctx().data_mut(|d| {
        d.insert_temp(batch_id, batch_mode);
        d.insert_temp(sel_id, selected_ids);
        d.insert_temp(tag_filter_id, tag_filter);
    });

    if !rendered_any {
        empty_state(
            ui,
            pal,
            if query.is_empty() {
                tr(&lang, "Cloud của tôi chưa có nội dung lưu trữ")
            } else {
                tr(&lang, "Không tìm thấy nội dung phù hợp trong Cloud")
            },
        );
    }

    if active_tab != CloudWorkspaceTab::Notes {
        draw_cloud_load_more(ui, state, runtime, pal, cloud_key, map_key, active_tab);
    }
}

fn open_cloud_media_item(
    state: &mut AppState,
    runtime: &RuntimeHandle,
    cloud_key: &ThreadKey,
    item: &right_drawer::SharedMediaItem,
    gallery_items: Vec<LightboxGalleryItem>,
    lang: &str,
) {
    if item.is_video {
        let title = if item.title.trim().is_empty() {
            right_drawer::filename_from_url(&item.full_url)
                .unwrap_or_else(|| "Video".to_string())
        } else {
            item.title.clone()
        };
        let mid = item
            .msg_id
            .clone()
            .unwrap_or_else(|| item.full_url.clone());
        let mut vp =
            VideoPlayerState::new_loading(mid.clone(), item.full_url.clone(), title.clone())
                .with_gallery_items(gallery_items);
        let vol = state.settings.notification_volume.clamp(0.1, 1.0);
        vp.volume = vol;
        vp.pre_mute_volume = vol;
        state.video_player = Some(vp);
        state.modal = ModalKind::VideoPlayer;
        runtime.send(UiCommand::OpenVideoPlayer {
            msg_id: mid,
            url: item.full_url.clone(),
            title,
        });
    } else {
        let title = if item.title.trim().is_empty() {
            tr(lang, "Cloud của tôi").to_string()
        } else {
            item.title.clone()
        };
        state.modal = ModalKind::ImageLightbox {
            title,
            url: item.full_url.clone(),
            image_key: avatar::image_key_for_url("msg_hd", &item.full_url),
            thread: Some(cloud_key.clone()),
            msg_id: item.msg_id.clone(),
            zoom: 1.0,
            rotation_quarter_turns: 0,
            fullscreen: false,
            gallery_items,
        };
    }
}

fn draw_cloud_file_row(
    ui: &mut egui::Ui,
    state: &mut AppState,
    runtime: &RuntimeHandle,
    pal: &ZaloPalette,
    cloud_key: &ThreadKey,
    file: &right_drawer::SharedFileItem,
    map_key: &str,
) {
    let lang = state.settings.ui_language.clone();
    let matched_msg = find_cloud_message(state, map_key, file.msg_id.as_deref());
    let store_item = if matched_msg.is_none() {
        find_cloud_store_item(
            state,
            map_key,
            &file.url,
            file.msg_id.as_deref(),
            "file",
        )
    } else {
        None
    };
    Frame::new()
        .fill(pal.card_bg)
        .corner_radius(CornerRadius::same(10))
        .stroke(Stroke::new(1.0, pal.border))
        .inner_margin(Margin::symmetric(14, 10))
        .show(ui, |ui| {
            ui.horizontal(|ui| {
                let (badge_rect, _) = ui.allocate_exact_size(Vec2::splat(34.0), Sense::hover());
                let ext = right_drawer::infer_file_ext(&file.name, &file.url, &file.file_ext);
                icons::paint_file_type_badge(ui.painter(), badge_rect, &ext);
                ui.add_space(10.0);

                let action_reserve = if matched_msg.is_some() {
                    320.0
                } else if store_item.is_some() {
                    286.0
                } else {
                    250.0
                };
                let text_w = (ui.available_width() - action_reserve).max(80.0);
                ui.allocate_ui_with_layout(
                    Vec2::new(text_w, 0.0),
                    Layout::top_down(Align::LEFT),
                    |ui| {
                        ui.add(
                            Label::new(theme::semibold(&file.name, 13.5, pal.text_primary))
                                .selectable(false)
                                .truncate(),
                        );
                        let mut meta_parts = Vec::new();
                        if file.size > 0 {
                            meta_parts.push(format_file_size(file.size));
                        }
                        if file.ts > 0 {
                            meta_parts.push(format_short_time(file.ts));
                        }
                        if !meta_parts.is_empty() {
                            ui.label(
                                RichText::new(meta_parts.join(" · "))
                                    .size(theme::scaled_size(12.0))
                                    .color(pal.text_muted),
                            );
                        }
                    },
                );

                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    if (matched_msg.is_some() || store_item.is_some())
                        && icons::icon_button(
                            ui,
                            Vec2::splat(28.0),
                            13.5,
                            IconKind::Trash,
                            pal.text_muted,
                            Color32::TRANSPARENT,
                            pal.hover_bg,
                            pal.selected_bg,
                            false,
                            6.0,
                            tr(&lang, "Xóa"),
                        )
                        .clicked()
                    {
                        if let Some(ref msg) = matched_msg {
                            open_delete_cloud_msg(state, cloud_key, msg.clone());
                        } else if let Some((ref mt, ref iid)) = store_item {
                            request_cloud_store_delete(
                                ui,
                                cloud_key.thread_id.as_str(),
                                file.name.clone(),
                                mt.clone(),
                                iid.clone(),
                            );
                        }
                    }
                    if let Some(ref msg) = matched_msg
                        && icons::icon_button(
                            ui,
                            Vec2::splat(28.0),
                            13.5,
                            IconKind::Forward,
                            pal.text_muted,
                            Color32::TRANSPARENT,
                            pal.hover_bg,
                            pal.selected_bg,
                            false,
                            6.0,
                            tr(&lang, "Chuyển tiếp"),
                        )
                        .clicked()
                    {
                        open_forward_cloud_msg(state, msg.clone());
                    }
                    if file.msg_id.is_some() && secondary_button(ui, pal, tr(&lang, "Đi tới")).clicked() {
                        right_drawer::jump_to_thread_message(
                            state,
                            runtime,
                            cloud_key,
                            file.msg_id.as_deref(),
                            None,
                        );
                    }
                    if secondary_button(ui, pal, tr(&lang, "Lưu về")).clicked() {
                        runtime.send(UiCommand::PickAndSaveMedia {
                            url: file.url.clone(),
                            default_filename: file.name.clone(),
                        });
                    }
                    draw_cloud_item_tag_chip(
                        ui,
                        state,
                        runtime,
                        pal,
                        cloud_key,
                        file.msg_id.as_deref(),
                        file.store_item_id.as_deref(),
                    );
                    if primary_button(ui, pal, tr(&lang, "Mở")).clicked() {
                        runtime.send(UiCommand::DownloadAndOpenFile {
                            url: file.url.clone(),
                            filename: file.name.clone(),
                        });
                    }
                });
            });
        });
}

fn draw_cloud_link_row(
    ui: &mut egui::Ui,
    state: &mut AppState,
    runtime: &RuntimeHandle,
    pal: &ZaloPalette,
    cloud_key: &ThreadKey,
    link: &right_drawer::SharedLinkItem,
    map_key: &str,
) {
    let lang = state.settings.ui_language.clone();
    let matched_msg = find_cloud_message(state, map_key, link.msg_id.as_deref());
    let store_item = if matched_msg.is_none() {
        find_cloud_store_item(
            state,
            map_key,
            &link.url,
            link.msg_id.as_deref(),
            "link",
        )
    } else {
        None
    };
    Frame::new()
        .fill(pal.card_bg)
        .corner_radius(CornerRadius::same(10))
        .stroke(Stroke::new(1.0, pal.border))
        .inner_margin(Margin::symmetric(14, 10))
        .show(ui, |ui| {
            ui.horizontal(|ui| {
                let (ic_r, _) = ui.allocate_exact_size(Vec2::splat(28.0), Sense::hover());
                icons::paint_icon(ui.painter(), ic_r.center(), 16.0, IconKind::Link, pal.accent_blue);
                ui.add_space(8.0);

                let action_reserve = if matched_msg.is_some() {
                    320.0
                } else if store_item.is_some() {
                    286.0
                } else {
                    250.0
                };
                let text_w = (ui.available_width() - action_reserve).max(80.0);
                ui.allocate_ui_with_layout(
                    Vec2::new(text_w, 0.0),
                    Layout::top_down(Align::LEFT),
                    |ui| {
                        ui.add(
                            Label::new(theme::semibold(&link.title, 13.5, pal.text_primary))
                                .selectable(false)
                                .truncate(),
                        );
                        ui.add(
                            Label::new(
                                RichText::new(&link.url)
                                    .size(theme::scaled_size(12.0))
                                    .color(pal.accent_blue),
                            )
                            .selectable(false)
                            .truncate(),
                        );
                    },
                );

                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    if (matched_msg.is_some() || store_item.is_some())
                        && icons::icon_button(
                            ui,
                            Vec2::splat(28.0),
                            13.5,
                            IconKind::Trash,
                            pal.text_muted,
                            Color32::TRANSPARENT,
                            pal.hover_bg,
                            pal.selected_bg,
                            false,
                            6.0,
                            tr(&lang, "Xóa"),
                        )
                        .clicked()
                    {
                        if let Some(ref msg) = matched_msg {
                            open_delete_cloud_msg(state, cloud_key, msg.clone());
                        } else if let Some((ref mt, ref iid)) = store_item {
                            let label = if link.title.trim().is_empty() {
                                link.url.clone()
                            } else {
                                link.title.clone()
                            };
                            request_cloud_store_delete(
                                ui,
                                cloud_key.thread_id.as_str(),
                                label,
                                mt.clone(),
                                iid.clone(),
                            );
                        }
                    }
                    if let Some(ref msg) = matched_msg
                        && icons::icon_button(
                            ui,
                            Vec2::splat(28.0),
                            13.5,
                            IconKind::Forward,
                            pal.text_muted,
                            Color32::TRANSPARENT,
                            pal.hover_bg,
                            pal.selected_bg,
                            false,
                            6.0,
                            tr(&lang, "Chuyển tiếp"),
                        )
                        .clicked()
                    {
                        open_forward_cloud_msg(state, msg.clone());
                    }
                    if link.msg_id.is_some() && secondary_button(ui, pal, tr(&lang, "Đi tới")).clicked() {
                        right_drawer::jump_to_thread_message(
                            state,
                            runtime,
                            cloud_key,
                            link.msg_id.as_deref(),
                            None,
                        );
                    }
                    if secondary_button(ui, pal, tr(&lang, "Sao chép")).clicked() {
                        right_drawer::copy_text_to_clipboard(
                            state,
                            &link.url,
                            tr(&lang, "Đã sao chép liên kết"),
                            tr(&lang, "Không sao chép được liên kết"),
                        );
                    }
                    draw_cloud_item_tag_chip(
                        ui,
                        state,
                        runtime,
                        pal,
                        cloud_key,
                        link.msg_id.as_deref(),
                        link.store_item_id.as_deref(),
                    );
                    if primary_button(ui, pal, tr(&lang, "Mở")).clicked()
                        && let Some(target_url) = right_drawer::normalize_open_url(&link.url)
                    {
                        crate::ui::open_url_in_app_or_browser(ui.ctx(), state, runtime, &target_url);
                    }
                });
            });
        });
}

fn draw_cloud_note_row(
    ui: &mut egui::Ui,
    state: &mut AppState,
    runtime: &RuntimeHandle,
    pal: &ZaloPalette,
    cloud_key: &ThreadKey,
    note: &DbMessage,
) {
    let lang = state.settings.ui_language.clone();
    Frame::new()
        .fill(pal.card_bg)
        .corner_radius(CornerRadius::same(10))
        .stroke(Stroke::new(1.0, pal.border))
        .inner_margin(Margin::symmetric(14, 10))
        .show(ui, |ui| {
            ui.horizontal(|ui| {
                let (ic_r, _) = ui.allocate_exact_size(Vec2::splat(28.0), Sense::hover());
                icons::paint_icon(
                    ui.painter(),
                    ic_r.center(),
                    16.0,
                    IconKind::Note,
                    pal.accent_blue,
                );
                ui.add_space(8.0);

                let text_w = (ui.available_width() - 250.0).max(80.0);
                ui.allocate_ui_with_layout(
                    Vec2::new(text_w, 0.0),
                    Layout::top_down(Align::LEFT),
                    |ui| {
                        ui.add(
                            Label::new(
                                RichText::new(note.content_text.trim())
                                    .size(theme::scaled_size(13.5))
                                    .color(pal.text_primary),
                            )
                            .selectable(false)
                            .wrap(),
                        );
                        if note.ts > 0 {
                            ui.label(
                                RichText::new(format_short_time(note.ts))
                                    .size(theme::scaled_size(11.5))
                                    .color(pal.text_muted),
                            );
                        }
                    },
                );

                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    if icons::icon_button(
                        ui,
                        Vec2::splat(28.0),
                        13.5,
                        IconKind::Trash,
                        pal.text_muted,
                        Color32::TRANSPARENT,
                        pal.hover_bg,
                        pal.selected_bg,
                        false,
                        6.0,
                        tr(&lang, "Xóa"),
                    )
                    .clicked()
                    {
                        open_delete_cloud_msg(state, cloud_key, note.clone());
                    }
                    if icons::icon_button(
                        ui,
                        Vec2::splat(28.0),
                        13.5,
                        IconKind::Forward,
                        pal.text_muted,
                        Color32::TRANSPARENT,
                        pal.hover_bg,
                        pal.selected_bg,
                        false,
                        6.0,
                        tr(&lang, "Chuyển tiếp"),
                    )
                    .clicked()
                    {
                        open_forward_cloud_msg(state, note.clone());
                    }
                    let jump_id = if !note.msg_id.is_empty() {
                        Some(note.msg_id.as_str())
                    } else if !note.cli_msg_id.is_empty() {
                        Some(note.cli_msg_id.as_str())
                    } else {
                        None
                    };
                    if jump_id.is_some() && secondary_button(ui, pal, tr(&lang, "Đi tới")).clicked() {
                        right_drawer::jump_to_thread_message(state, runtime, cloud_key, jump_id, None);
                    }
                    draw_cloud_item_tag_chip(
                        ui,
                        state,
                        runtime,
                        pal,
                        cloud_key,
                        cloud_msg_tag_key(note),
                        None,
                    );
                    if secondary_button(ui, pal, tr(&lang, "Sao chép")).clicked() {
                        right_drawer::copy_text_to_clipboard(
                            state,
                            note.content_text.trim(),
                            tr(&lang, "Đã sao chép văn bản"),
                            tr(&lang, "Không sao chép được văn bản"),
                        );
                    }
                });
            });
        });
}

fn cloud_last_id_for_tab(
    state: &AppState,
    map_key: &str,
    media_tab: RightDrawerMediaTab,
) -> Option<String> {
    state.media_store_by_thread.get(map_key).and_then(|items| {
        items
            .iter()
            .rev()
            .find(|item| right_drawer::media_store_item_matches_tab(&item.media_type, media_tab))
            .map(|item| item.item_id.clone())
    })
}

fn draw_cloud_load_more(
    ui: &mut egui::Ui,
    state: &AppState,
    runtime: &RuntimeHandle,
    pal: &ZaloPalette,
    cloud_key: &ThreadKey,
    map_key: &str,
    active_tab: CloudWorkspaceTab,
) {
    let candidate_tabs: &[RightDrawerMediaTab] = match active_tab {
        CloudWorkspaceTab::All => &[
            RightDrawerMediaTab::Images,
            RightDrawerMediaTab::Files,
            RightDrawerMediaTab::Links,
            RightDrawerMediaTab::Voice,
        ],
        CloudWorkspaceTab::Media => &[RightDrawerMediaTab::Images],
        CloudWorkspaceTab::Files => &[RightDrawerMediaTab::Files],
        CloudWorkspaceTab::Links => &[RightDrawerMediaTab::Links],
        CloudWorkspaceTab::Voice => &[RightDrawerMediaTab::Voice],
        CloudWorkspaceTab::Notes => &[],
    };
    let remaining_tabs: Vec<RightDrawerMediaTab> = candidate_tabs
        .iter()
        .copied()
        .filter(|tab| {
            state
                .media_store_has_more
                .get(&(cloud_key.clone(), *tab))
                .copied()
                .unwrap_or(true)
        })
        .collect();
    if remaining_tabs.is_empty() {
        return;
    }

    let lang = state.settings.ui_language.clone();
    ui.add_space(10.0);
    ui.vertical_centered(|ui| {
        if secondary_button(ui, pal, tr(&lang, "Tải thêm từ Cloud")).clicked() {
            for media_tab in remaining_tabs {
                let last_id = cloud_last_id_for_tab(state, map_key, media_tab);
                runtime.send(UiCommand::FetchMediaStorePage {
                    thread: cloud_key.clone(),
                    media_type: media_tab,
                    last_id,
                });
            }
        }
    });
}

pub fn draw_todo_workspace(ui: &mut egui::Ui, state: &mut AppState, runtime: &RuntimeHandle) {
    let pal = theme::resolve_palette(
        state.theme,
        state.settings.accent_preset,
        state.settings.high_contrast_override,
    );

    let boot_id = ui.make_persistent_id("todo_workspace_boot_loaded");
    let boot_done = ui.ctx().data(|d| d.get_temp::<bool>(boot_id).unwrap_or(false));
    if !boot_done {
        ui.ctx().data_mut(|d| d.insert_temp(boot_id, true));
        state.todos_loading = true;
        runtime.send(UiCommand::LoadTodos(state.todo_filter));
    }

    let form_expanded_id = ui.make_persistent_id("todo_create_form_expanded");
    let form_expanded = ui
        .ctx()
        .data(|d| d.get_temp::<bool>(form_expanded_id).unwrap_or(false));

    egui::CentralPanel::default()
        .frame(Frame::new().fill(pal.chat_bg))
        .show(ui, |ui| {
            ui.spacing_mut().item_spacing = Vec2::ZERO;
            draw_todo_header(ui, state, runtime, &pal);

            let expanded_now = ui
                .ctx()
                .data(|d| d.get_temp::<bool>(form_expanded_id).unwrap_or(form_expanded));

            ScrollArea::vertical()
                .id_salt("todo_workspace_scroll")
                .auto_shrink([false, false])
                .show(ui, |ui| {
                    Frame::new()
                        .inner_margin(Margin::symmetric(24, 16))
                        .show(ui, |ui| {
                            if expanded_now {
                                draw_todo_create_form(ui, state, runtime, &pal);
                                ui.add_space(16.0);
                            }
                            draw_todo_list(ui, state, runtime, &pal);
                        });
                });
        });
}

fn draw_todo_header(
    ui: &mut egui::Ui,
    state: &mut AppState,
    runtime: &RuntimeHandle,
    pal: &ZaloPalette,
) {
    let lang = state.settings.ui_language.clone();
    let header_resp = Frame::new()
        .fill(if theme::is_glass_theme(state.theme) {
            Color32::TRANSPARENT
        } else {
            pal.header_bg
        })
        .inner_margin(Margin::symmetric(20, 14))
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.horizontal_wrapped(|ui| {
                ui.spacing_mut().item_spacing = Vec2::new(8.0, 8.0);

                ui.horizontal(|ui| {
                    ui.spacing_mut().item_spacing.x = 8.0;
                    let (ic_r, _) = ui.allocate_exact_size(Vec2::splat(22.0), Sense::hover());
                    icons::paint_icon(
                        ui.painter(),
                        ic_r.center(),
                        18.0,
                        IconKind::Todo,
                        pal.accent_blue,
                    );
                    ui.label(theme::semibold(
                        tr(&lang, "Giao việc"),
                        16.5,
                        pal.text_primary,
                    ));
                });

                for (tab, label) in [
                    (TodoFilterTab::All, tr(&lang, "Tất cả")),
                    (TodoFilterTab::Following, tr(&lang, "Tôi theo dõi")),
                    (TodoFilterTab::CreatedByMe, tr(&lang, "Tôi giao")),
                    (TodoFilterTab::AssignedToMe, tr(&lang, "Tôi cần làm")),
                ] {
                    let active = state.todo_filter == tab;
                    if filter_chip(ui, pal, label, None, active).clicked()
                        && state.todo_filter != tab
                    {
                        state.todo_filter = tab;
                        state.todos_loading = true;
                        runtime.send(UiCommand::LoadTodos(tab));
                    }
                }

                if secondary_button(ui, pal, tr(&lang, "Lịch hẹn")).clicked() {
                    state.modal = ModalKind::CalendarModal;
                }

                if secondary_button(ui, pal, tr(&lang, "Làm mới")).clicked() {
                    state.todos_loading = true;
                    runtime.send(UiCommand::LoadTodos(state.todo_filter));
                }

                let form_expanded_id = ui.make_persistent_id("todo_create_form_expanded");
                let mut form_expanded = ui
                    .ctx()
                    .data(|d| d.get_temp::<bool>(form_expanded_id).unwrap_or(false));
                let toggle_label = if form_expanded {
                    tr(&lang, "Ẩn biểu mẫu")
                } else {
                    tr(&lang, "+ Tạo công việc mới")
                };
                if primary_button(ui, pal, toggle_label).clicked() {
                    form_expanded = !form_expanded;
                    ui.ctx()
                        .data_mut(|d| d.insert_temp(form_expanded_id, form_expanded));
                }
            });
        });

    ui.painter().hline(
        header_resp.response.rect.x_range(),
        header_resp.response.rect.bottom() - 0.5,
        Stroke::new(1.0, pal.divider),
    );
}

pub(crate) fn collect_assignable_people(state: &AppState) -> Vec<(String, String)> {
    let mut by_uid: HashMap<String, String> = HashMap::new();
    for u in state.users.values() {
        if u.is_friend && !u.uid.is_empty() && u.uid != state.self_uid {
            let label = state.user_display_label(&u.uid, &u.display_name);
            by_uid.insert(u.uid.clone(), label);
        }
    }
    for group in state.groups.values() {
        for member in &group.members {
            let uid = member.uid.trim();
            if uid.is_empty() || uid == state.self_uid || by_uid.contains_key(uid) {
                continue;
            }
            let fallback = if member.display_name.trim().is_empty() {
                uid.to_string()
            } else {
                member.display_name.clone()
            };
            let label = state.user_display_label(uid, &fallback);
            by_uid.insert(uid.to_string(), label);
        }
        for uid in &group.member_ids {
            let uid = uid.trim();
            if uid.is_empty() || uid == state.self_uid || by_uid.contains_key(uid) {
                continue;
            }
            let label = state.user_display_label(uid, uid);
            by_uid.insert(uid.to_string(), label);
        }
    }
    let mut people: Vec<(String, String)> = by_uid.into_iter().collect();
    people.sort_by_key(|a| vietnamese_sort_key(&a.1));
    people
}

pub(crate) fn sync_todo_due_inputs_from_days(
    due_days: i32,
    date_str: &mut String,
    time_str: &mut String,
) {
    if due_days > 0 {
        let target = Local::now() + Duration::days(due_days as i64);
        *date_str = target.format("%d/%m/%Y").to_string();
        if time_str.trim().is_empty() {
            *time_str = "17:00".to_string();
        }
    } else {
        date_str.clear();
        time_str.clear();
    }
}

pub(crate) fn format_todo_due_inputs(due_ms: i64) -> (String, String) {
    if due_ms <= 0 {
        return (String::new(), String::new());
    }
    let normalized_ms = if due_ms < 10_000_000_000 {
        due_ms.saturating_mul(1000)
    } else {
        due_ms
    };
    if let Some(dt) = Local.timestamp_millis_opt(normalized_ms).single() {
        (
            dt.format("%d/%m/%Y").to_string(),
            dt.format("%H:%M").to_string(),
        )
    } else {
        (String::new(), String::new())
    }
}

pub(crate) fn parse_todo_due_millis(date_str: &str, time_str: &str) -> Result<Option<i64>, String> {
    let d_trim = date_str.trim();
    let t_trim = time_str.trim();
    if d_trim.is_empty() && t_trim.is_empty() {
        return Ok(None);
    }
    if d_trim.is_empty() {
        return Err("Vui lòng nhập ngày hạn theo dạng DD/MM/YYYY".to_string());
    }
    let mut d_parts = d_trim.split('/');
    let (Some(day_s), Some(mon_s), Some(yr_s), None) =
        (d_parts.next(), d_parts.next(), d_parts.next(), d_parts.next())
    else {
        return Err("Ngày hạn không hợp lệ (dùng DD/MM/YYYY)".to_string());
    };
    let (Ok(day), Ok(month), Ok(year)) = (
        day_s.trim().parse::<u32>(),
        mon_s.trim().parse::<u32>(),
        yr_s.trim().parse::<i32>(),
    ) else {
        return Err("Ngày hạn không hợp lệ (dùng DD/MM/YYYY)".to_string());
    };
    if !(1970..=2100).contains(&year) {
        return Err("Năm hạn không hợp lệ".to_string());
    }
    let Some(date) = NaiveDate::from_ymd_opt(year, month, day) else {
        return Err("Ngày hạn không tồn tại trên lịch".to_string());
    };

    let (hour, min) = if t_trim.is_empty() {
        (17, 0)
    } else {
        let mut t_parts = t_trim.split(':');
        let (Some(h_s), Some(m_s), None) = (t_parts.next(), t_parts.next(), t_parts.next()) else {
            return Err("Giờ hạn không hợp lệ (dùng HH:MM)".to_string());
        };
        let (Ok(h), Ok(m)) = (h_s.trim().parse::<u32>(), m_s.trim().parse::<u32>()) else {
            return Err("Giờ hạn không hợp lệ (dùng HH:MM)".to_string());
        };
        if h >= 24 || m >= 60 {
            return Err("Giờ hạn phải trong khoảng 00:00 đến 23:59".to_string());
        }
        (h, m)
    };
    let Some(time) = NaiveTime::from_hms_opt(hour, min, 0) else {
        return Err("Giờ hạn không hợp lệ".to_string());
    };
    let ndt = date.and_time(time);
    let local_dt = Local
        .from_local_datetime(&ndt)
        .single()
        .or_else(|| Local.from_local_datetime(&ndt).earliest())
        .or_else(|| Local.from_local_datetime(&ndt).latest())
        .ok_or_else(|| "Không quy đổi được thời gian địa phương".to_string())?;
    Ok(Some(local_dt.timestamp_millis()))
}

fn json_str_or_num(val: Option<&serde_json::Value>) -> Option<String> {
    let val = val?;
    if let Some(s) = val.as_str() {
        let trimmed = s.trim();
        if !trimmed.is_empty() {
            return Some(trimmed.to_string());
        }
    } else if let Some(n) = val.as_i64() {
        if n != 0 {
            return Some(n.to_string());
        }
    } else if let Some(u) = val.as_u64()
        && u != 0
    {
        return Some(u.to_string());
    }
    None
}

pub(crate) fn extract_todo_source_link(extra_json: &str) -> Option<(ThreadKey, String)> {
    let trimmed = extra_json.trim();
    if trimmed.is_empty() {
        return None;
    }
    let val: serde_json::Value = serde_json::from_str(trimmed).ok()?;
    let msg_id = [
        "msgId",
        "msg_id",
        "globalMsgId",
        "global_msg_id",
        "cliMsgId",
        "cli_msg_id",
    ]
    .iter()
    .find_map(|k| json_str_or_num(val.get(k)))?;

    let group_hint = ["groupId", "group_id"]
        .iter()
        .find_map(|k| json_str_or_num(val.get(k)));
    let thread_id = group_hint.clone().or_else(|| {
        ["threadId", "thread_id", "destId", "dest_id", "toUid", "uid"]
            .iter()
            .find_map(|k| json_str_or_num(val.get(k)))
    })?;

    let is_group = group_hint.is_some()
        || val
            .get("isGroup")
            .or_else(|| val.get("is_group"))
            .is_some_and(|v| v.as_bool() == Some(true) || v.as_i64() == Some(1))
        || val
            .get("threadType")
            .or_else(|| val.get("thread_type"))
            .and_then(|v| v.as_i64())
            == Some(1);

    let thread = if is_group {
        ThreadKey::group(&thread_id)
    } else {
        ThreadKey::user(&thread_id)
    };
    Some((thread, msg_id))
}

struct PeoplePickerConfig<'a> {
    id_salt: &'a str,
    title_prefix: &'a str,
    empty_summary: &'a str,
    empty_item_label: &'a str,
    empty_is_self: bool,
}

fn draw_people_multi_picker(
    ui: &mut egui::Ui,
    state: &AppState,
    pal: &ZaloPalette,
    people: &[(String, String)],
    selected_uids: &mut Vec<String>,
    search: &mut String,
    cfg: PeoplePickerConfig<'_>,
) {
    let lang = state.settings.ui_language.as_str();
    let title_prefix = tr(lang, cfg.title_prefix);
    let empty_summary = tr(lang, cfg.empty_summary);
    let empty_item_label = tr(lang, cfg.empty_item_label);
    let selected_label = if selected_uids.is_empty() {
        format!("{title_prefix}: {empty_summary}")
    } else if selected_uids.len() == 1 {
        let uid = &selected_uids[0];
        let name = if uid == &state.self_uid {
            tr(lang, "Bản thân").to_string()
        } else {
            state.user_display_label(uid, uid)
        };
        format!("{title_prefix}: {name}")
    } else {
        let first = state.user_display_label(&selected_uids[0], &selected_uids[0]);
        format!(
            "{title_prefix}: {} {} ({first}, ...)",
            selected_uids.len(),
            tr(lang, "người")
        )
    };
    ui.push_id(cfg.id_salt, |ui| {
        let pick_btn = right_drawer::dropdown_button(
            ui,
            pal,
            &selected_label,
            !selected_uids.is_empty(),
            Vec2::new(140.0, 28.0),
            theme::scaled_size(12.5),
            8.0,
        );
        Popup::menu(&pick_btn)
            .close_behavior(PopupCloseBehavior::CloseOnClickOutside)
            .width(264.0)
            .show(|ui| {
                ui.add(
                    TextEdit::singleline(search)
                        .hint_text(tr(lang, "Tìm bạn bè hoặc thành viên..."))
                        .desired_width(f32::INFINITY),
                );
                ui.add_space(4.0);
                let empty_selected = selected_uids.is_empty() && cfg.empty_is_self;
                if right_drawer::menu_check_row(ui, pal, empty_item_label, empty_selected)
                    .clicked()
                {
                    selected_uids.clear();
                }
                ui.separator();
                let q = fold_vietnamese(search.trim());
                ScrollArea::vertical()
                    .id_salt(("people_picker_scroll", cfg.id_salt))
                    .max_height(220.0)
                    .show(ui, |ui| {
                    let mut any = false;
                    for (uid, name) in people {
                        if !q.is_empty()
                            && !fold_vietnamese(name).contains(&q)
                            && !fold_vietnamese(uid).contains(&q)
                        {
                            continue;
                        }
                        any = true;
                        let selected = selected_uids.contains(uid);
                        if right_drawer::menu_check_row(ui, pal, name, selected).clicked() {
                            if let Some(pos) = selected_uids.iter().position(|x| x == uid) {
                                selected_uids.remove(pos);
                            } else {
                                selected_uids.push(uid.clone());
                            }
                        }
                    }
                    if !any {
                        ui.label(
                            RichText::new(tr(lang, "Không tìm thấy người phù hợp"))
                                .size(theme::scaled_size(12.0))
                                .color(pal.text_muted),
                        );
                    }
                });
            });
    });
}

pub(crate) fn draw_assignee_multi_picker(
    ui: &mut egui::Ui,
    state: &AppState,
    pal: &ZaloPalette,
    people: &[(String, String)],
    selected_uids: &mut Vec<String>,
    search: &mut String,
) {
    draw_people_multi_picker(
        ui,
        state,
        pal,
        people,
        selected_uids,
        search,
        PeoplePickerConfig {
            id_salt: "assignee_picker",
            title_prefix: "Giao cho",
            empty_summary: "Bản thân",
            empty_item_label: "Bản thân (mặc định)",
            empty_is_self: true,
        },
    );
}

pub(crate) fn draw_watchers_multi_picker(
    ui: &mut egui::Ui,
    state: &AppState,
    pal: &ZaloPalette,
    people: &[(String, String)],
    selected_uids: &mut Vec<String>,
    search: &mut String,
) {
    draw_people_multi_picker(
        ui,
        state,
        pal,
        people,
        selected_uids,
        search,
        PeoplePickerConfig {
            id_salt: "watcher_picker",
            title_prefix: "Người theo dõi",
            empty_summary: "Không có",
            empty_item_label: "Bỏ chọn người theo dõi",
            empty_is_self: false,
        },
    );
}

fn submit_todo_draft(state: &AppState, runtime: &RuntimeHandle, draft: &mut TodoDraftState) {
    if draft.title.trim().is_empty() {
        return;
    }
    match parse_todo_due_millis(&draft.due_date_str, &draft.due_time_str) {
        Ok(due_date) => {
            let assignees = if draft.assignee_uids.is_empty() {
                if state.self_uid.is_empty() {
                    Vec::new()
                } else {
                    vec![state.self_uid.clone()]
                }
            } else {
                draft.assignee_uids.clone()
            };
            runtime.send(UiCommand::CreateTodo(CreateTodoInput {
                content: draft.title.trim().to_string(),
                description: draft.description.trim().to_string(),
                assignees,
                watchers: draft.watcher_uids.clone(),
                due_date,
                date_default_type: None,
                status: Some(0),
                extra: None,
                schedule: None,
            }));
            draft.title.clear();
            draft.description.clear();
            draft.watcher_uids.clear();
            draft.error = None;
        }
        Err(err_msg) => {
            draft.error = Some(tr(&state.settings.ui_language, &err_msg).to_string());
        }
    }
}

fn draw_todo_create_form(
    ui: &mut egui::Ui,
    state: &mut AppState,
    runtime: &RuntimeHandle,
    pal: &ZaloPalette,
) {
    let lang = state.settings.ui_language.clone();
    let draft_id = ui.make_persistent_id("todo_create_draft");
    let mut draft = ui
        .ctx()
        .data(|d| d.get_temp::<TodoDraftState>(draft_id).unwrap_or_default());

    let people = collect_assignable_people(state);

    Frame::new()
        .fill(pal.card_bg)
        .corner_radius(CornerRadius::same(10))
        .stroke(Stroke::new(1.0, pal.border))
        .inner_margin(Margin::same(14))
        .show(ui, |ui| {
            ui.label(theme::semibold(
                tr(&lang, "Tạo công việc mới"),
                14.0,
                pal.text_primary,
            ));
            ui.add_space(8.0);

            let title_resp = ui.add(
                TextEdit::singleline(&mut draft.title)
                    .hint_text(tr(&lang, "Nhập nội dung công việc..."))
                    .desired_width(f32::INFINITY),
            );
            let enter_submit = (title_resp.lost_focus() || title_resp.has_focus())
                && ui.input(|i| i.key_pressed(Key::Enter) && !i.modifiers.shift);
            ui.add_space(6.0);
            ui.add(
                TextEdit::multiline(&mut draft.description)
                    .hint_text(tr(&lang, "Mô tả chi tiết (không bắt buộc)"))
                    .desired_rows(2)
                    .desired_width(f32::INFINITY),
            );
            ui.add_space(8.0);

            ui.horizontal_wrapped(|ui| {
                ui.spacing_mut().item_spacing = egui::vec2(8.0, 6.0);

                draw_assignee_multi_picker(
                    ui,
                    state,
                    pal,
                    &people,
                    &mut draft.assignee_uids,
                    &mut draft.assignee_search,
                );
                draw_watchers_multi_picker(
                    ui,
                    state,
                    pal,
                    &people,
                    &mut draft.watcher_uids,
                    &mut draft.watcher_search,
                );

                for (days, label) in [
                    (0, tr(&lang, "Không hạn")),
                    (1, tr(&lang, "Ngày mai")),
                    (3, tr(&lang, "3 ngày")),
                    (7, tr(&lang, "7 ngày")),
                ] {
                    if filter_chip(ui, pal, label, None, draft.due_days == days).clicked() {
                        draft.due_days = days;
                        draft.error = None;
                        sync_todo_due_inputs_from_days(
                            days,
                            &mut draft.due_date_str,
                            &mut draft.due_time_str,
                        );
                    }
                }

                ui.label(
                    RichText::new(tr(&lang, "Ngày:"))
                        .size(theme::scaled_size(12.0))
                        .color(pal.text_muted),
                );
                if ui
                    .add_sized(
                        Vec2::new(92.0, 26.0),
                        TextEdit::singleline(&mut draft.due_date_str).hint_text("DD/MM/YYYY"),
                    )
                    .changed()
                {
                    draft.due_days = -1;
                    draft.error = None;
                }
                ui.label(
                    RichText::new(tr(&lang, "Giờ:"))
                        .size(theme::scaled_size(12.0))
                        .color(pal.text_muted),
                );
                if ui
                    .add_sized(
                        Vec2::new(56.0, 26.0),
                        TextEdit::singleline(&mut draft.due_time_str).hint_text("HH:MM"),
                    )
                    .changed()
                {
                    draft.due_days = -1;
                    draft.error = None;
                }

                let cal_lbl = tr(&lang, "Chọn lịch");
                let cal_btn = ui
                    .add(
                        Button::new(
                            RichText::new(cal_lbl)
                                .size(theme::scaled_size(12.0))
                                .color(pal.accent_blue),
                        )
                        .fill(pal.selected_bg)
                        .stroke(Stroke::new(1.0, pal.border))
                        .corner_radius(CornerRadius::same(8))
                        .min_size(Vec2::new(0.0, 26.0)),
                    )
                    .on_hover_cursor(CursorIcon::PointingHand);
                cal_btn.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Button, true, cal_lbl));
                Popup::menu(&cal_btn)
                    .id(ui.make_persistent_id("todo_create_visual_calendar"))
                    .close_behavior(PopupCloseBehavior::CloseOnClickOutside)
                    .width(244.0)
                    .show(|ui| {
                        let ym_id = ui.make_persistent_id("todo_create_cal_ym");
                        let now_local = Local::now();
                        let (mut view_year, mut view_month) = ui.ctx().data(|d| {
                            d.get_temp::<(i32, u32)>(ym_id)
                                .unwrap_or((now_local.year(), now_local.month()))
                        });
                        ui.horizontal(|ui| {
                            if ui.small_button("<").clicked() {
                                if view_month == 1 {
                                    view_month = 12;
                                    view_year -= 1;
                                } else {
                                    view_month -= 1;
                                }
                            }
                            ui.label(theme::semibold(
                                format!("{} {view_month:02}/{view_year}", tr(&lang, "Tháng")),
                                12.5,
                                pal.text_primary,
                            ));
                            if ui.small_button(">").clicked() {
                                if view_month == 12 {
                                    view_month = 1;
                                    view_year += 1;
                                } else {
                                    view_month += 1;
                                }
                            }
                        });
                        ui.ctx()
                            .data_mut(|d| d.insert_temp(ym_id, (view_year, view_month)));

                        ui.add_space(4.0);
                        let days_in_m = {
                            let (ny, nm) = if view_month == 12 {
                                (view_year + 1, 1)
                            } else {
                                (view_year, view_month + 1)
                            };
                            NaiveDate::from_ymd_opt(ny, nm, 1)
                                .and_then(|d| d.pred_opt())
                                .map(|d| d.day())
                                .unwrap_or(30)
                        };
                        let first_offset = NaiveDate::from_ymd_opt(view_year, view_month, 1)
                            .map(|d| d.weekday().num_days_from_monday())
                            .unwrap_or(0);

                        egui::Grid::new("todo_create_cal_grid")
                            .spacing(Vec2::splat(3.0))
                            .show(ui, |ui| {
                                for wd in ["T2", "T3", "T4", "T5", "T6", "T7", "CN"] {
                                    ui.label(
                                        RichText::new(tr(&lang, wd))
                                            .size(theme::scaled_size(10.5))
                                            .color(pal.text_muted),
                                    );
                                }
                                ui.end_row();
                                for _ in 0..first_offset {
                                    ui.label("");
                                }
                                for day in 1..=days_in_m {
                                    let candidate_str =
                                        format!("{day:02}/{view_month:02}/{view_year:04}");
                                    let is_selected = draft.due_date_str.trim() == candidate_str;
                                    if ui
                                        .add(
                                            Button::new(
                                                RichText::new(format!("{day}"))
                                                    .size(theme::scaled_size(11.0))
                                                    .color(if is_selected {
                                                        Color32::WHITE
                                                    } else {
                                                        pal.text_primary
                                                    }),
                                            )
                                            .fill(if is_selected {
                                                pal.primary_btn_bg
                                            } else {
                                                pal.input_bg
                                            })
                                            .corner_radius(CornerRadius::same(4))
                                            .min_size(Vec2::splat(24.0)),
                                        )
                                        .on_hover_cursor(CursorIcon::PointingHand)
                                        .clicked()
                                    {
                                        draft.due_date_str = candidate_str;
                                        if draft.due_time_str.trim().is_empty() {
                                            draft.due_time_str = "17:00".to_string();
                                        }
                                        draft.due_days = -1;
                                        draft.error = None;
                                    }
                                    if (first_offset + day).is_multiple_of(7) {
                                        ui.end_row();
                                    }
                                }
                            });

                        ui.separator();
                        ui.horizontal_wrapped(|ui| {
                            ui.spacing_mut().item_spacing = Vec2::splat(4.0);
                            for slot in ["09:00", "12:00", "14:00", "17:00", "20:00"] {
                                let active = draft.due_time_str.trim() == slot;
                                if filter_chip(ui, pal, slot, None, active).clicked() {
                                    draft.due_time_str = slot.to_string();
                                    if draft.due_date_str.trim().is_empty() {
                                        draft.due_date_str =
                                            now_local.format("%d/%m/%Y").to_string();
                                    }
                                    draft.due_days = -1;
                                    draft.error = None;
                                }
                            }
                        });
                    });

                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    let can_submit = !draft.title.trim().is_empty();
                    let submit_lbl = tr(&lang, "Giao việc");
                    let submit_resp = theme::action_button(
                        ui,
                        can_submit,
                        Button::new(theme::semibold(
                            submit_lbl,
                            13.0,
                            if can_submit {
                                Color32::WHITE
                            } else {
                                pal.text_muted
                            },
                        ))
                        .fill(if can_submit {
                            pal.primary_btn_bg
                        } else {
                            pal.input_bg
                        })
                        .corner_radius(CornerRadius::same(8))
                        .min_size(Vec2::new(92.0, 32.0)),
                    );
                    submit_resp.widget_info(|| {
                        egui::WidgetInfo::labeled(egui::Role::Button, can_submit, submit_lbl)
                    });
                    let btn_clicked = submit_resp.clicked();
                    if btn_clicked || (enter_submit && can_submit) {
                        submit_todo_draft(state, runtime, &mut draft);
                    }
                });
            });

            if let Some(ref err_msg) = draft.error {
                ui.add_space(6.0);
                ui.label(
                    RichText::new(tr(&lang, err_msg))
                        .size(theme::scaled_size(12.0))
                        .color(pal.danger_red),
                );
            }
        });

    ui.ctx().data_mut(|d| d.insert_temp(draft_id, draft));
}

fn normalize_todo_ts_ms(raw: i64) -> i64 {
    if raw <= 0 {
        0
    } else if raw < 10_000_000_000 {
        raw.saturating_mul(1000)
    } else {
        raw
    }
}

fn draw_todo_list(
    ui: &mut egui::Ui,
    state: &mut AppState,
    runtime: &RuntimeHandle,
    pal: &ZaloPalette,
) {
    let lang = state.settings.ui_language.clone();
    let sub_id = ui.make_persistent_id("todo_status_sub_filter");
    let sort_id = ui.make_persistent_id("todo_sort_mode");
    let search_id = ui.make_persistent_id("todo_search_query");
    let mut sub_filter = ui
        .ctx()
        .data(|d| d.get_temp::<TodoStatusSubFilter>(sub_id).unwrap_or_default());
    let mut sort_mode = ui
        .ctx()
        .data(|d| d.get_temp::<TodoSortMode>(sort_id).unwrap_or_default());
    let mut search = ui
        .ctx()
        .data(|d| d.get_temp::<String>(search_id).unwrap_or_default());

    let now_ms = Utc::now().timestamp_millis();
    let total_count = state.todos.len();
    let pending_count = state.todos.iter().filter(|t| t.status == 0).count();
    let overdue_count = state
        .todos
        .iter()
        .filter(|t| t.status == 0 && t.due_date > 0 && normalize_todo_ts_ms(t.due_date) < now_ms)
        .count();
    let done_count = state.todos.iter().filter(|t| t.status != 0).count();

    ui.horizontal_wrapped(|ui| {
        ui.spacing_mut().item_spacing = egui::vec2(8.0, 8.0);
        for (filter, label, count) in [
            (TodoStatusSubFilter::All, tr(&lang, "Tất cả"), total_count),
            (
                TodoStatusSubFilter::Pending,
                tr(&lang, "Đang thực hiện"),
                pending_count,
            ),
            (TodoStatusSubFilter::Overdue, tr(&lang, "Quá hạn"), overdue_count),
            (TodoStatusSubFilter::Completed, tr(&lang, "Đã xong"), done_count),
        ] {
            let chip_label = format!("{label} ({count})");
            if filter_chip(ui, pal, &chip_label, None, sub_filter == filter).clicked() {
                sub_filter = filter;
            }
        }

        let sort_label = match sort_mode {
            TodoSortMode::Newest => tr(&lang, "Sắp xếp: Mới tạo"),
            TodoSortMode::EarliestDue => tr(&lang, "Sắp xếp: Hạn sớm nhất"),
        };
        let sort_resp = ui
            .add(
                Button::new(RichText::new(sort_label).size(theme::scaled_size(12.0)).color(pal.text_primary))
                    .fill(pal.card_bg)
                    .stroke(Stroke::new(1.0, pal.border))
                    .corner_radius(CornerRadius::same(14)),
            )
            .on_hover_cursor(CursorIcon::PointingHand);
        sort_resp.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Button, true, sort_label));
        if sort_resp.clicked() {
            sort_mode = match sort_mode {
                TodoSortMode::Newest => TodoSortMode::EarliestDue,
                TodoSortMode::EarliestDue => TodoSortMode::Newest,
            };
        }

        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
            Frame::new()
                .fill(pal.input_bg)
                .corner_radius(CornerRadius::same(16))
                .stroke(Stroke::new(1.0, pal.border))
                .inner_margin(Margin::symmetric(10, 4))
                .show(ui, |ui| {
                    ui.set_width(240.0);
                    ui.horizontal(|ui| {
                        let (ic_r, _) = ui.allocate_exact_size(Vec2::splat(16.0), Sense::hover());
                        icons::paint_icon(
                            ui.painter(),
                            ic_r.center(),
                            13.5,
                            IconKind::Search,
                            pal.text_muted,
                        );
                        let reserve = if search.is_empty() { 0.0 } else { 26.0 };
                        let edit_w = (ui.available_width() - reserve).max(60.0);
                        ui.add_sized(
                            Vec2::new(edit_w, 24.0),
                            TextEdit::singleline(&mut search)
                                .frame(Frame::NONE)
                                .hint_text(tr(&lang, "Tìm kiếm công việc...")),
                        );
                        if !search.is_empty()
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
                            search.clear();
                        }
                    });
                });
        });
    });

    ui.ctx().data_mut(|d| {
        d.insert_temp(sub_id, sub_filter);
        d.insert_temp(sort_id, sort_mode);
        d.insert_temp(search_id, search.clone());
    });
    ui.add_space(12.0);

    if state.todos_loading && state.todos.is_empty() {
        empty_state(ui, pal, tr(&lang, "Đang tải danh sách công việc..."));
        return;
    }

    let q = fold_vietnamese(search.trim());
    let mut filtered: Vec<TodoItem> = state
        .todos
        .iter()
        .filter(|todo| match sub_filter {
            TodoStatusSubFilter::All => true,
            TodoStatusSubFilter::Pending => todo.status == 0,
            TodoStatusSubFilter::Overdue => {
                todo.status == 0
                    && todo.due_date > 0
                    && normalize_todo_ts_ms(todo.due_date) < now_ms
            }
            TodoStatusSubFilter::Completed => todo.status != 0,
        })
        .filter(|todo| {
            if q.is_empty() {
                return true;
            }
            if fold_vietnamese(&todo.content).contains(&q)
                || fold_vietnamese(&todo.description).contains(&q)
            {
                return true;
            }
            todo.assignees
                .iter()
                .chain(todo.watchers.iter())
                .any(|uid| fold_vietnamese(&state.user_display_label(uid, uid)).contains(&q))
        })
        .cloned()
        .collect();

    match sort_mode {
        TodoSortMode::Newest => {
            filtered.sort_by(|a, b| {
                normalize_todo_ts_ms(b.update_time)
                    .cmp(&normalize_todo_ts_ms(a.update_time))
                    .then_with(|| b.id.cmp(&a.id))
            });
        }
        TodoSortMode::EarliestDue => {
            filtered.sort_by(|a, b| {
                let da = normalize_todo_ts_ms(a.due_date);
                let db = normalize_todo_ts_ms(b.due_date);
                let key_a = if da > 0 { (0u8, da) } else { (1u8, i64::MAX) };
                let key_b = if db > 0 { (0u8, db) } else { (1u8, i64::MAX) };
                key_a
                    .cmp(&key_b)
                    .then_with(|| normalize_todo_ts_ms(b.update_time).cmp(&normalize_todo_ts_ms(a.update_time)))
            });
        }
    }

    if filtered.is_empty() {
        empty_state(
            ui,
            pal,
            if state.todos.is_empty() {
                tr(&lang, "Chưa có công việc nào")
            } else {
                tr(&lang, "Không tìm thấy công việc phù hợp")
            },
        );
        return;
    }

    for todo in &filtered {
        ui.push_id(("todo_item", &todo.id), |ui| {
            draw_todo_row(ui, state, runtime, pal, todo);
            ui.add_space(8.0);
        });
    }
    if state.todo_has_more {
        ui.add_space(6.0);
        ui.vertical_centered(|ui| {
            if secondary_button(ui, pal, tr(&lang, "Tải thêm")).clicked() {
                runtime.send(UiCommand::LoadMoreTodos);
            }
        });
    }
}

fn draw_todo_row(
    ui: &mut egui::Ui,
    state: &mut AppState,
    runtime: &RuntimeHandle,
    pal: &ZaloPalette,
    todo: &TodoItem,
) {
    let lang = state.settings.ui_language.clone();
    let is_done = todo.status != 0;
    let source_link = extract_todo_source_link(&todo.extra_json);
    let mut open_detail = false;
    let mut source_link_clicked = false;
    Frame::new()
        .fill(pal.card_bg)
        .corner_radius(CornerRadius::same(10))
        .stroke(Stroke::new(1.0, pal.border))
        .inner_margin(Margin::symmetric(14, 12))
        .show(ui, |ui| {
            ui.horizontal(|ui| {
                let mut checked = is_done;
                if ui.checkbox(&mut checked, "").changed() {
                    let next_status = if checked { 1 } else { 0 };
                    if let Some(target) = state.todos.iter_mut().find(|t| t.id == todo.id) {
                        target.status = next_status;
                    }
                    runtime.send(UiCommand::UpdateTodoStatus {
                        todo_id: todo.id.clone(),
                        status: next_status,
                    });
                }

                ui.add_space(6.0);
                let text_w = (ui.available_width() - 120.0).max(120.0);
                let body_resp = ui
                    .allocate_ui_with_layout(
                        Vec2::new(text_w, 0.0),
                        Layout::top_down(Align::LEFT),
                        |ui| {
                            ui.spacing_mut().item_spacing.y = 3.0;
                            let mut title_rt = theme::semibold(
                                &todo.content,
                                14.0,
                                if is_done {
                                    pal.text_muted
                                } else {
                                    pal.text_primary
                                },
                            );
                            if is_done {
                                title_rt = title_rt.strikethrough();
                            }
                            if ui
                                .add(
                                    Label::new(title_rt)
                                        .sense(Sense::click())
                                        .selectable(false)
                                        .wrap(),
                                )
                                .on_hover_cursor(CursorIcon::PointingHand)
                                .on_hover_text(tr(&lang, "Xem chi tiết công việc"))
                                .clicked()
                            {
                                open_detail = true;
                            }

                            if !todo.description.trim().is_empty() {
                                ui.add(
                                    Label::new(
                                        RichText::new(todo.description.trim())
                                            .size(theme::scaled_size(12.5))
                                            .color(pal.text_secondary),
                                    )
                                    .selectable(false)
                                    .wrap(),
                                );
                            }

                        ui.horizontal_wrapped(|ui| {
                            ui.spacing_mut().item_spacing = egui::vec2(8.0, 4.0);
                            if !todo.creator.is_empty() {
                                let creator_name = if todo.creator == state.self_uid {
                                    tr(&lang, "Bạn").to_string()
                                } else {
                                    state.user_display_label(&todo.creator, &todo.creator)
                                };
                                ui.label(
                                    RichText::new(format!(
                                        "{}: {creator_name}",
                                        tr(&lang, "Người giao")
                                    ))
                                    .size(theme::scaled_size(11.5))
                                    .color(pal.text_muted),
                                );
                            }
                            if !todo.assignees.is_empty() {
                                let names: Vec<String> = todo
                                    .assignees
                                    .iter()
                                    .map(|uid| {
                                        if uid == &state.self_uid {
                                            tr(&lang, "Bạn").to_string()
                                        } else {
                                            state.user_display_label(uid, uid)
                                        }
                                    })
                                    .collect();
                                ui.label(
                                    RichText::new(format!(
                                        "{}: {}",
                                        tr(&lang, "Thực hiện"),
                                        names.join(", ")
                                    ))
                                    .size(theme::scaled_size(11.5))
                                    .color(pal.text_secondary),
                                );
                            }
                            if !todo.watchers.is_empty() {
                                let names: Vec<String> = todo
                                    .watchers
                                    .iter()
                                    .map(|uid| {
                                        if uid == &state.self_uid {
                                            tr(&lang, "Bạn").to_string()
                                        } else {
                                            state.user_display_label(uid, uid)
                                        }
                                    })
                                    .collect();
                                ui.label(
                                    RichText::new(format!(
                                        "{}: {}",
                                        tr(&lang, "Theo dõi"),
                                        names.join(", ")
                                    ))
                                    .size(theme::scaled_size(11.5))
                                    .color(pal.text_muted),
                                );
                            }
                            if todo.due_date > 0 {
                                let due_ms = if todo.due_date < 10_000_000_000 {
                                    todo.due_date.saturating_mul(1000)
                                } else {
                                    todo.due_date
                                };
                                let due_str = Local
                                    .timestamp_millis_opt(due_ms)
                                    .single()
                                    .map(|dt| dt.format("%d/%m/%Y %H:%M").to_string())
                                    .unwrap_or_else(|| format_short_time(due_ms));
                                let overdue = !is_done && due_ms < Utc::now().timestamp_millis();
                                ui.label(
                                    RichText::new(format!(
                                        "{}: {due_str}{}",
                                        tr(&lang, "Hạn"),
                                        if overdue {
                                            format!(" ({})", tr(&lang, "Quá hạn"))
                                        } else {
                                            String::new()
                                        }
                                    ))
                                    .size(theme::scaled_size(11.5))
                                    .color(if overdue {
                                        pal.danger_red
                                    } else {
                                        pal.reminder_accent
                                    }),
                                );
                            }
                            if let Some((src_thread, src_msg_id)) = source_link.clone()
                                && ui
                                    .add(
                                        Button::new(
                                            RichText::new(tr(&lang, "Xem tin nhắn gốc"))
                                                .size(theme::scaled_size(11.5))
                                                .color(pal.accent_blue),
                                        )
                                        .frame(false),
                                    )
                                    .on_hover_cursor(CursorIcon::PointingHand)
                                    .clicked()
                            {
                                source_link_clicked = true;
                                right_drawer::jump_to_thread_message(
                                    state,
                                    runtime,
                                    &src_thread,
                                    Some(&src_msg_id),
                                    None,
                                );
                            }
                        });
                    },
                )
                .response;
                if !source_link_clicked && body_resp.interact(Sense::click()).clicked() {
                    open_detail = true;
                }

                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    ui.spacing_mut().item_spacing.x = 4.0;
                    if icons::icon_button(
                        ui,
                        Vec2::splat(28.0),
                        14.0,
                        IconKind::Trash,
                        pal.text_muted,
                        Color32::TRANSPARENT,
                        pal.hover_bg,
                        pal.selected_bg,
                        false,
                        6.0,
                        tr(&lang, "Xóa công việc"),
                    )
                    .clicked()
                    {
                        state.modal = ModalKind::Confirm(ConfirmAction::DeleteTodo {
                            todo_id: todo.id.clone(),
                        });
                    }
                    if icons::icon_button(
                        ui,
                        Vec2::splat(28.0),
                        14.0,
                        IconKind::Edit,
                        pal.text_muted,
                        Color32::TRANSPARENT,
                        pal.hover_bg,
                        pal.selected_bg,
                        false,
                        6.0,
                        tr(&lang, "Sửa công việc"),
                    )
                    .clicked()
                    {
                        let (due_date_str, due_time_str) = format_todo_due_inputs(todo.due_date);
                        state.modal = ModalKind::EditTodo {
                            todo: todo.clone(),
                            content: todo.content.clone(),
                            description: todo.description.clone(),
                            due_date_str,
                            due_time_str,
                            assignee_uids: todo.assignees.clone(),
                        };
                    }
                    if icons::icon_button(
                        ui,
                        Vec2::splat(28.0),
                        14.0,
                        IconKind::Reminder,
                        pal.accent_blue,
                        Color32::TRANSPARENT,
                        pal.hover_bg,
                        pal.selected_bg,
                        false,
                        6.0,
                        tr(&lang, "Nhắc việc"),
                    )
                    .clicked()
                    {
                        runtime.send(UiCommand::DingTodo(todo.id.clone()));
                    }
                });
            });
        });

    if open_detail {
        state.modal = ModalKind::TodoDetail {
            todo_id: todo.id.clone(),
        };
        runtime.send(UiCommand::LoadTodoDetail(todo.id.clone()));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn vietnamese_collation_groups_diacritics_into_ascii_sections() {
        assert_eq!(friend_section_key("Đức"), 'D');
        assert_eq!(friend_section_key("đạt"), 'D');
        assert_eq!(friend_section_key("Ánh"), 'A');
        assert_eq!(friend_section_key("Ấn"), 'A');
        assert_eq!(friend_section_key("Ăn"), 'A');
        assert_eq!(friend_section_key("Ưng"), 'U');
        assert_eq!(friend_section_key("Ôn"), 'O');
        assert_eq!(friend_section_key("Ơi"), 'O');
        assert_eq!(friend_section_key("Êm"), 'E');
        assert_eq!(friend_section_key("Ý"), 'Y');
        assert_eq!(friend_section_key("090123"), '#');

        assert!(vietnamese_sort_key("Đức") < vietnamese_sort_key("Lan"));
        assert!(vietnamese_sort_key("Ánh") < vietnamese_sort_key("Bình"));
    }

    #[test]
    fn todo_due_date_parsing_handles_empty_valid_and_invalid_inputs() {
        assert_eq!(parse_todo_due_millis("", ""), Ok(None));
        assert!(parse_todo_due_millis("", "09:30").is_err());
        assert!(parse_todo_due_millis("31/02/2026", "09:00").is_err());
        assert!(parse_todo_due_millis("15/05/2026", "25:00").is_err());
        let ms = parse_todo_due_millis("5/11/2026", "9:30")
            .expect("valid date/time")
            .expect("some timestamp");
        let (d, t) = format_todo_due_inputs(ms);
        assert_eq!(d, "05/11/2026");
        assert_eq!(t, "09:30");
    }

    #[test]
    fn extract_todo_source_link_parses_user_and_group_extra() {
        let user_extra = r#"{"threadId":"10002","threadType":0,"msgId":"999001"}"#;
        assert_eq!(
            extract_todo_source_link(user_extra),
            Some((ThreadKey::user("10002"), "999001".to_string()))
        );
        let group_extra = r#"{"groupId":888001,"msgId":777222}"#;
        assert_eq!(
            extract_todo_source_link(group_extra),
            Some((ThreadKey::group("888001"), "777222".to_string()))
        );
        assert_eq!(extract_todo_source_link(""), None);
    }
}
