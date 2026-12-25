use std::collections::{HashMap, HashSet};
use std::f32::consts::{FRAC_PI_2, PI};

use chrono::{Duration, Local, NaiveDate, TimeZone, Utc};
use egui::{
    Align, Align2, Color32, CornerRadius, CursorIcon, FontFamily, FontId, Frame, Label, Layout,
    Margin, Mesh, Popup, PopupCloseBehavior, Pos2, Rect, RichText, Sense, Shape, Stroke,
    StrokeKind, TextFormat, UiBuilder, Vec2,
    containers::menu::{MenuConfig, SubMenuButton},
    epaint::Vertex,
    text::LayoutJob,
};
use zalo_proto::crypto::md5_hex;
use zalo_proto::models::{ConversationLabel, FindUserResult, MuteDuration, ThreadType};
use zalo_store::{
    DbConversation, DbGroup, DbMediaStoreItem, DbMessage, DbUser, fold_vietnamese, thread_type,
};

use crate::i18n::tr;
use crate::runtime::RuntimeHandle;
use crate::state::{
    AppState, AttachmentRenderKind, AuthPhase, ConfirmAction, ConvFilter, GroupMgmtTab, ModalKind,
    NavTab, SearchDateFilter, SearchTypeFilter, StatusBadgeTone, ThreadKey, UiCommand,
    UserPresenceStatus, UserStatusBadge, WsConnectionStatus, format_file_size, format_short_time,
    format_user_presence_label, parse_message_attachment,
};
use crate::theme::{self, FONT_BOLD, FONT_SEMIBOLD, ZaloPalette};
use crate::ui::avatar;
use crate::ui::icons::{self, IconKind};
use crate::ui::motion;
use crate::ui::right_drawer::{self, TTL_OPTIONS, format_ttl_label};

const SEARCH_FRIENDS_INITIAL: usize = 10;
const SEARCH_GROUPS_INITIAL: usize = 15;
const SEARCH_MSGS_INITIAL: usize = 25;
const SEARCH_FILES_INITIAL: usize = 10;
const SEARCH_LINKS_INITIAL: usize = 10;

#[derive(Clone, Copy, PartialEq, Eq, Default)]
enum SearchCategoryFilter {
    #[default]
    All,
    Messages,
    Files,
    Links,
}

#[derive(Clone, Default)]
struct SearchUiState {
    query: String,
    category: SearchCategoryFilter,
    selected_idx: Option<usize>,
    friends_expanded: bool,
    groups_expanded: bool,
    msgs_expanded: bool,
    files_expanded: bool,
    links_expanded: bool,
}

#[derive(Clone, Copy)]
struct SearchHeaderState {
    has_focus: bool,
    enter_submitted: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum RemoteLookupKind {
    Phone { auto_queried: bool },
    Username,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
enum ConvExtraFilter {
    #[default]
    None,
    AllCombined,
    Oa,
    Mentions,
}

#[derive(Debug, Clone, Default)]
struct SearchCustomDateRange {
    enabled: bool,
    from_input: String,
    to_input: String,
    from_ms: Option<i64>,
    to_ms: Option<i64>,
    error: Option<String>,
}

#[derive(Debug, Clone, Default)]
struct LabelPopupQuickCrud {
    creating: bool,
    editing_id: Option<String>,
    text_input: String,
    emoji_input: String,
    color_idx: usize,
}

const QUICK_LABEL_COLORS: &[&str] = &[
    "#0068FF", "#E53935", "#FB8C00", "#43A047", "#8E24AA", "#00897B", "#F4511E", "#546E7A",
];

fn conv_extra_filter_id() -> egui::Id {
    egui::Id::unique("conv_extra_filter")
}

fn search_custom_date_id() -> egui::Id {
    egui::Id::unique("search_custom_date_range")
}

fn active_custom_search_ts(ctx: &egui::Context) -> (Option<i64>, Option<i64>) {
    let custom = ctx.data(|d| {
        d.get_temp::<SearchCustomDateRange>(search_custom_date_id())
            .unwrap_or_default()
    });
    if custom.enabled {
        (custom.from_ms, custom.to_ms)
    } else {
        (None, None)
    }
}

fn should_dispatch_sidebar_global_search(
    has_hidden_pin: bool,
    pin_matches: bool,
    active_trimmed: &str,
) -> bool {
    if active_trimmed.chars().count() < 2 || pin_matches {
        return false;
    }
    if has_hidden_pin
        && active_trimmed.len() < 4
        && active_trimmed.chars().all(|c| c.is_ascii_digit())
    {
        return false;
    }
    true
}

fn sync_and_prune_selected_labels(state: &mut AppState) -> Vec<ConversationLabel> {
    if state.selected_label_ids.is_empty()
        && let Some(ref lid) = state.selected_label_filter
    {
        state.selected_label_ids.push(lid.clone());
    }
    state
        .selected_label_ids
        .retain(|id| state.labels.iter().any(|l| &l.id == id));
    if state.selected_label_ids.len() == 1 {
        state.selected_label_filter = Some(state.selected_label_ids[0].clone());
    } else {
        state.selected_label_filter = None;
    }
    let selected_label_ids = &state.selected_label_ids;
    state
        .labels
        .iter()
        .filter(|l| selected_label_ids.contains(&l.id))
        .cloned()
        .collect()
}

fn parse_dmy_date_ms(lang: &str, raw: &str, end_of_day: bool) -> Result<Option<i64>, String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Ok(None);
    }
    let date = NaiveDate::parse_from_str(trimmed, "%d/%m/%Y")
        .map_err(|_| tr(lang, "Định dạng ngày DD/MM/YYYY").to_string())?;
    let ndt = if end_of_day {
        date.and_hms_milli_opt(23, 59, 59, 999)
    } else {
        date.and_hms_milli_opt(0, 0, 0, 0)
    }
    .ok_or_else(|| tr(lang, "Ngày không hợp lệ").to_string())?;
    let local_dt = Local
        .from_local_datetime(&ndt)
        .single()
        .or_else(|| Local.from_local_datetime(&ndt).earliest())
        .or_else(|| Local.from_local_datetime(&ndt).latest())
        .ok_or_else(|| tr(lang, "Không quy đổi được ngày").to_string())?;
    Ok(Some(local_dt.timestamp_millis()))
}

fn normalize_ts_ms(raw_ts: i64) -> i64 {
    if raw_ts > 0 && raw_ts < 10_000_000_000 {
        raw_ts.saturating_mul(1000)
    } else {
        raw_ts
    }
}

fn conv_is_oa(ctx: &egui::Context, state: &AppState, conv: &DbConversation) -> bool {
    if conv.thread_type != thread_type::USER || conv.is_cloud {
        return false;
    }
    if conv_is_oa_verified_cached(ctx, state, &conv.thread_id) {
        return true;
    }
    state
        .users
        .get(&conv.thread_id)
        .is_some_and(|u| u.account_type > 0 || !u.oa_info_json.trim().is_empty())
}

fn search_ui_state_id() -> egui::Id {
    egui::Id::unique("conv_list_search_ui")
}

fn recent_searches_open_id() -> egui::Id {
    egui::Id::unique("conv_recent_searches_open")
}

fn recent_searches_rect_id() -> egui::Id {
    egui::Id::unique("conv_recent_searches_rect")
}

fn recent_searches_synced_uid_id() -> egui::Id {
    egui::Id::unique("conv_recent_searches_synced_uid")
}

fn conv_row_height() -> f32 {
    (68.0 * theme::current_font_scale().max(1.0)).min(82.0)
}

fn menu_frame(ui: &egui::Ui, pal: &ZaloPalette, dark: bool) -> Frame {
    Frame::menu(ui.style())
        .fill(pal.card_bg)
        .stroke(Stroke::new(1.0, pal.border))
        .shadow(theme::popover_shadow(dark))
}

fn cached_label_ids_for<'a>(
    cache: &'a mut HashMap<String, (String, Vec<String>)>,
    conv: &DbConversation,
) -> &'a [String] {
    let ttype = ThreadKey::from_db(&conv.thread_id, conv.thread_type).thread_type;
    let key = AppState::thread_map_key(&conv.thread_id, ttype);
    let needs_rebuild = match cache.get(&key) {
        Some((raw, _)) => raw != &conv.labels_json,
        None => true,
    };
    if needs_rebuild {
        let parsed = AppState::conversation_label_ids(conv);
        cache.insert(key.clone(), (conv.labels_json.clone(), parsed));
    }
    &cache.get(&key).expect("inserted conv label cache").1
}

fn find_folded_match_ranges(text: &str, query: &str) -> Vec<(usize, usize)> {
    let folded_needle = fold_vietnamese(query.trim());
    if text.is_empty() || folded_needle.is_empty() {
        return Vec::new();
    }

    let mut folded_text = String::with_capacity(text.len());
    let mut byte_map: Vec<(usize, usize)> = Vec::with_capacity(text.len());
    for (orig_start, ch) in text.char_indices() {
        let orig_end = orig_start + ch.len_utf8();
        if ('\u{0300}'..='\u{036F}').contains(&ch) {
            for idx in (0..byte_map.len()).rev() {
                if byte_map[idx].1 == orig_start {
                    byte_map[idx].1 = orig_end;
                } else {
                    break;
                }
            }
            continue;
        }
        let mut buf = [0u8; 4];
        let single = ch.encode_utf8(&mut buf);
        let folded_piece = fold_vietnamese(single);
        for _ in folded_piece.as_bytes() {
            byte_map.push((orig_start, orig_end));
        }
        folded_text.push_str(&folded_piece);
    }

    let mut ranges: Vec<(usize, usize)> = Vec::new();
    let mut search_from = 0usize;
    while search_from <= folded_text.len() {
        let Some(rel) = folded_text[search_from..].find(&folded_needle) else {
            break;
        };
        let f_start = search_from + rel;
        let f_end = f_start + folded_needle.len();
        if f_start < f_end && f_end <= byte_map.len() {
            let orig_s = byte_map[f_start].0;
            let orig_e = byte_map[f_end - 1].1;
            if let Some(last) = ranges.last_mut()
                && orig_s <= last.1
            {
                last.1 = last.1.max(orig_e);
            } else {
                ranges.push((orig_s, orig_e));
            }
        }
        search_from = f_end.max(search_from + 1);
    }
    ranges
}

fn highlighted_text_job(
    text: &str,
    query: &str,
    base_size: f32,
    normal_family: FontFamily,
    normal_color: Color32,
    highlight_color: Color32,
) -> LayoutJob {
    let scaled_px = theme::scaled_size(base_size);
    let normal_fmt = TextFormat {
        font_id: FontId::new(scaled_px, normal_family),
        color: normal_color,
        ..Default::default()
    };
    let ranges = find_folded_match_ranges(text, query);
    if ranges.is_empty() {
        return LayoutJob::single_section(text.to_string(), normal_fmt);
    }
    let highlight_fmt = TextFormat {
        font_id: FontId::new(scaled_px, FontFamily::Name(FONT_BOLD.into())),
        color: highlight_color,
        ..Default::default()
    };
    let mut job = LayoutJob::default();
    let mut cursor = 0usize;
    for (s, e) in ranges {
        if s > cursor {
            job.append(&text[cursor..s], 0.0, normal_fmt.clone());
        }
        job.append(&text[s..e], 0.0, highlight_fmt.clone());
        cursor = e;
    }
    if cursor < text.len() {
        job.append(&text[cursor..], 0.0, normal_fmt);
    }
    job
}

fn paint_star_badge(painter: &egui::Painter, center: Pos2, outer_r: f32, color: Color32) {
    let inner_r = outer_r * 0.44;
    let mut mesh = Mesh::default();
    mesh.vertices.push(Vertex {
        pos: center,
        uv: egui::epaint::WHITE_UV,
        color,
    });
    for i in 0..10 {
        let angle = -FRAC_PI_2 + (i as f32) * (PI / 5.0);
        let r = if i % 2 == 0 { outer_r } else { inner_r };
        mesh.vertices.push(Vertex {
            pos: Pos2::new(center.x + angle.cos() * r, center.y + angle.sin() * r),
            uv: egui::epaint::WHITE_UV,
            color,
        });
    }
    for i in 1..10_u32 {
        mesh.add_triangle(0, i, i + 1);
    }
    mesh.add_triangle(0, 10, 1);
    painter.add(Shape::mesh(mesh));
}

fn clear_global_search(state: &mut AppState) {
    state.conv_search.clear();
    state.global_search_query.clear();
    state.global_search_messages.clear();
    state.global_search_files.clear();
    state.global_search_links.clear();
    state.global_search_phone_result = None;
    state.search_date_filter = SearchDateFilter::All;
    state.search_type_filter = SearchTypeFilter::All;
}

fn save_recent_search(runtime: &RuntimeHandle, raw_query: &str) {
    let trimmed = raw_query.trim();
    if !trimmed.is_empty() {
        runtime.send(UiCommand::SaveRecentSearch {
            query: trimmed.to_string(),
        });
    }
}

fn is_user_online_at(state: &AppState, uid: &str, now_ms: i64) -> bool {
    uid != state.self_uid && state.is_user_online(uid, now_ms)
}

pub(crate) fn conv_matches_filter(
    state: &AppState,
    conv: &DbConversation,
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

#[cfg(test)]
fn conv_filter_unread_count(state: &AppState, filter: ConvFilter, hidden_unlocked: bool) -> i32 {
    if filter == ConvFilter::Hidden && !hidden_unlocked {
        return 0;
    }
    state
        .conversations
        .iter()
        .filter(|c| {
            conv_matches_filter(state, c, filter, hidden_unlocked)
                && c.unread_count > 0
                && !c.is_muted
        })
        .map(|c| c.unread_count.max(0))
        .sum()
}

pub fn draw(ui: &mut egui::Ui, state: &mut AppState, runtime: &RuntimeHandle) {
    let pal = theme::resolve_palette(
        state.theme,
        state.settings.accent_preset,
        state.settings.high_contrast_override,
    );
    let dragging_files = ui.input(|i| !i.raw.hovered_files.is_empty());
    if dragging_files {
        state.drop_target_thread = None;
    }

    egui::Panel::left("conv_list")
        .resizable(true)
        .default_size(344.0)
        .min_size(260.0)
        .max_size(440.0)
        .show_separator_line(false)
        .frame(
            Frame::new()
                .fill(pal.sidebar_bg)
                .inner_margin(Margin::same(0)),
        )
        .show(ui, |ui| {
            let panel_rect = ui.max_rect();

            draw_ws_status_banner(ui, state, runtime, &pal);
            draw_conv_list_banner(ui, state, runtime, &pal);
            draw_offline_queue_banner(ui, state, runtime, &pal);
            let search_header = draw_search_header(ui, state, runtime, &pal);
            draw_filter_tabs(ui, state, runtime, &pal);

            let trimmed_raw = state.conv_search.trim().to_string();
            let now_ms = Utc::now().timestamp_millis();
            let hidden_unlocked = state.is_hidden_unlocked(now_ms);
            let any_focused = ui.ctx().memory(|m| m.focused().is_some());
            let pointer_in_panel = ui.rect_contains_pointer(panel_rect);
            let search_nav_active = matches!(state.modal, ModalKind::None)
                && (search_header.has_focus || (!any_focused && pointer_in_panel));

            if trimmed_raw.is_empty() {
                ui.ctx().data_mut(|d| {
                    d.remove::<SearchUiState>(search_ui_state_id());
                    d.remove::<SearchCustomDateRange>(search_custom_date_id());
                });
            } else {
                state.scroll_to_selected_conv = false;
                ui.ctx().data_mut(|d| {
                    d.insert_temp(recent_searches_open_id(), false);
                    d.remove::<Rect>(recent_searches_rect_id());
                });
            }

            let prev_recent_open = ui
                .ctx()
                .data(|d| d.get_temp::<bool>(recent_searches_open_id()).unwrap_or(false));
            let prev_recent_rect = ui
                .ctx()
                .data(|d| d.get_temp::<Rect>(recent_searches_rect_id()));
            let pointer_in_recent = prev_recent_rect.is_some_and(|r| {
                ui.input(|i| i.pointer.latest_pos().is_some_and(|p| r.contains(p)))
            });
            let recent_active = trimmed_raw.is_empty()
                && !state.recent_searches.is_empty()
                && (search_header.has_focus || (prev_recent_open && pointer_in_recent));

            egui::ScrollArea::vertical()
                .id_salt("conv_scroll")
                .auto_shrink([false, false])
                .show(ui, |ui| {
                    if !trimmed_raw.is_empty() {
                        draw_global_search_results(
                            ui,
                            state,
                            runtime,
                            &pal,
                            &trimmed_raw,
                            hidden_unlocked,
                            search_nav_active,
                            search_header.enter_submitted,
                        );
                        return;
                    }

                    if recent_active {
                        draw_recent_searches_section(ui, state, runtime, &pal);
                    } else {
                        ui.ctx().data_mut(|d| {
                            d.insert_temp(recent_searches_open_id(), false);
                            d.remove::<Rect>(recent_searches_rect_id());
                        });
                    }

                    if state.conv_filter == ConvFilter::Hidden && !hidden_unlocked {
                        state.scroll_to_selected_conv = false;
                        draw_hidden_locked_state(ui, state, &pal);
                        return;
                    }

                    let extra_filter = ui
                        .ctx()
                        .data(|d| d.get_temp::<ConvExtraFilter>(conv_extra_filter_id()).unwrap_or_default());
                    let active_label_ids: Vec<String> = if !state.selected_label_ids.is_empty() {
                        state.selected_label_ids.clone()
                    } else if let Some(lid) = state.selected_label_filter.clone() {
                        vec![lid]
                    } else {
                        Vec::new()
                    };
                    let partition_empty = extra_filter == ConvExtraFilter::None
                        && matches!(state.conv_filter, ConvFilter::Priority | ConvFilter::Groups);
                    let mut main_indices: Vec<usize> = Vec::new();
                    let mut empty_group_indices: Vec<usize> = Vec::new();
                    for idx in 0..state.conversations.len() {
                        let conv_ref = &state.conversations[idx];
                        let matches_base = match extra_filter {
                            ConvExtraFilter::None => conv_matches_filter(
                                state,
                                conv_ref,
                                state.conv_filter,
                                hidden_unlocked,
                            ),
                            ConvExtraFilter::AllCombined => !conv_ref.is_hidden,
                            ConvExtraFilter::Oa => {
                                !conv_ref.is_hidden && conv_is_oa(ui.ctx(), state, conv_ref)
                            }
                            ConvExtraFilter::Mentions => {
                                !conv_ref.is_hidden
                                    && conv_ref.thread_type == thread_type::GROUP
                                    && conv_ref.unread_mentions > 0
                            }
                        };
                        if !matches_base {
                            continue;
                        }
                        let conv = &state.conversations[idx];
                        if !active_label_ids.is_empty() {
                            let assigned =
                                cached_label_ids_for(&mut state.conv_label_ids_cache, conv);
                            if !assigned.iter().any(|id| active_label_ids.contains(id)) {
                                continue;
                            }
                        }
                        if partition_empty {
                            let is_selected = state.selected_thread.as_ref().is_some_and(|s| {
                                s.thread_id == conv.thread_id && s.db_type() == conv.thread_type
                            });
                            let is_empty_group = !is_selected
                                && conv.thread_type == thread_type::GROUP
                                && !conv.is_pinned
                                && conv.unread_count <= 0
                                && conv.last_msg_ts == 0
                                && cached_label_ids_for(&mut state.conv_label_ids_cache, conv)
                                    .is_empty();
                            if is_empty_group {
                                empty_group_indices.push(idx);
                                continue;
                            }
                        }
                        main_indices.push(idx);
                    }

                    if main_indices.is_empty() && empty_group_indices.is_empty() {
                        state.scroll_to_selected_conv = false;
                        draw_empty_conversations(ui, state, &pal);
                        return;
                    }

                    let visible_indices: Vec<usize> = if state.empty_groups_expanded {
                        main_indices
                            .iter()
                            .copied()
                            .chain(empty_group_indices.iter().copied())
                            .collect()
                    } else {
                        main_indices.clone()
                    };
                    if !visible_indices.is_empty()
                        && !ui.ctx().egui_wants_keyboard_input()
                        && !state.composer_autocomplete_open
                        && matches!(state.modal, ModalKind::None)
                    {
                        let (arrow_up, arrow_down) = ui.ctx().input_mut(|i| {
                            let up = i.consume_key(egui::Modifiers::NONE, egui::Key::ArrowUp);
                            let down = !up
                                && i.consume_key(egui::Modifiers::NONE, egui::Key::ArrowDown);
                            (up, down)
                        });
                        if arrow_up || arrow_down {
                            let cur_pos = state.selected_thread.as_ref().and_then(|sel| {
                                visible_indices.iter().position(|&idx| {
                                    let c = &state.conversations[idx];
                                    c.thread_id == sel.thread_id && c.thread_type == sel.db_type()
                                })
                            });
                            let next_pos = match (arrow_up, cur_pos) {
                                (true, Some(p)) => p.saturating_sub(1),
                                (true, None) => visible_indices.len().saturating_sub(1),
                                (false, Some(p)) => (p + 1).min(visible_indices.len() - 1),
                                (false, None) => 0,
                            };
                            let target_idx = visible_indices[next_pos];
                            let target_key = {
                                let c = &state.conversations[target_idx];
                                ThreadKey::from_db(&c.thread_id, c.thread_type)
                            };
                            if state.selected_thread.as_ref() != Some(&target_key) {
                                select_thread(state, runtime, target_key);
                            }
                            state.scroll_to_selected_conv = true;
                        }
                    }

                    ui.add_space(4.0);
                    let row_h = conv_row_height();
                    let row_avail_w = ui.available_width();
                    for idx in main_indices {
                        let expected_rect =
                            Rect::from_min_size(ui.cursor().min, Vec2::new(row_avail_w, row_h));
                        let visible = ui.is_rect_visible(expected_rect.expand(row_h));
                        let (is_selected_scroll, popup_open) = {
                            let conv = &state.conversations[idx];
                            let is_sel = state.scroll_to_selected_conv
                                && state.selected_thread.as_ref().is_some_and(|s| {
                                    s.thread_id == conv.thread_id && s.db_type() == conv.thread_type
                                });
                            let more_popup_id = ui
                                .scope_id()
                                .with((&conv.thread_id, conv.thread_type))
                                .with(("conv_more_popup", &conv.thread_id, conv.thread_type));
                            (is_sel, Popup::is_id_open(ui.ctx(), more_popup_id))
                        };
                        if !is_selected_scroll && !popup_open && !visible {
                            ui.allocate_space(Vec2::new(row_avail_w, row_h));
                            continue;
                        }
                        let conv = state.conversations[idx].clone();
                        ui.push_id((&conv.thread_id, conv.thread_type), |ui| {
                            draw_conversation_row(ui, state, runtime, &pal, &conv);
                        });
                    }

                    if !empty_group_indices.is_empty() {
                        draw_empty_groups_footer(
                            ui,
                            state,
                            runtime,
                            &pal,
                            &empty_group_indices,
                        );
                    }
                    state.scroll_to_selected_conv = false;
                    ui.add_space(6.0);
                });

            ui.painter().vline(
                panel_rect.right() - 0.5,
                panel_rect.y_range(),
                Stroke::new(1.0, pal.divider),
            );
        });
}

fn draw_empty_conversations(ui: &mut egui::Ui, state: &mut AppState, pal: &ZaloPalette) {
    let lang = state.settings.ui_language.clone();
    let extra_filter = ui
        .ctx()
        .data(|d| d.get_temp::<ConvExtraFilter>(conv_extra_filter_id()).unwrap_or_default());
    let has_label_filter =
        !state.selected_label_ids.is_empty() || state.selected_label_filter.is_some();
    ui.add_space(32.0);
    ui.vertical_centered(|ui| {
        let empty_text = if has_label_filter {
            tr(&lang, "Không có hội thoại phù hợp với nhãn đã chọn")
        } else {
            match extra_filter {
                ConvExtraFilter::AllCombined if state.conversations.is_empty() => {
                    tr(&lang, "Chưa có hội thoại nào")
                }
                ConvExtraFilter::AllCombined => tr(&lang, "Không có hội thoại phù hợp"),
                ConvExtraFilter::Oa => tr(&lang, "Không có hội thoại Official Account nào"),
                ConvExtraFilter::Mentions => tr(&lang, "Không có nhắc đến nào chưa đọc"),
                ConvExtraFilter::None => match state.conv_filter {
                    ConvFilter::Hidden => tr(&lang, "Chưa có trò chuyện ẩn nào"),
                    ConvFilter::Other => tr(&lang, "Chưa có hội thoại ở mục Khác"),
                    ConvFilter::Unread => tr(&lang, "Không có tin nhắn chưa đọc"),
                    ConvFilter::Groups => tr(&lang, "Chưa có nhóm trò chuyện nào"),
                    ConvFilter::Strangers => tr(&lang, "Không có tin nhắn từ người lạ"),
                    ConvFilter::Priority if state.conversations.is_empty() => {
                        tr(&lang, "Chưa có hội thoại nào")
                    }
                    ConvFilter::Priority => tr(&lang, "Không có hội thoại phù hợp"),
                },
            }
        };
        ui.label(theme::regular(empty_text, 13.5, pal.text_muted));
        if has_label_filter
            || state.conv_filter != ConvFilter::Priority
            || extra_filter != ConvExtraFilter::None
        {
            ui.add_space(12.0);
            let clear_btn = egui::Button::new(theme::semibold(
                tr(&lang, "Xóa bộ lọc"),
                12.5,
                pal.accent_blue,
            ))
            .fill(pal.selected_bg)
            .stroke(Stroke::new(1.0, pal.control_border))
            .corner_radius(CornerRadius::same(8))
            .min_size(Vec2::new(100.0, 28.0));
            if theme::action_button(ui, true, clear_btn).clicked() {
                state.selected_label_ids.clear();
                state.selected_label_filter = None;
                state.conv_filter = ConvFilter::Priority;
                ui.ctx()
                    .data_mut(|d| d.insert_temp(conv_extra_filter_id(), ConvExtraFilter::None));
            }
        }
    });
}

fn draw_conv_list_banner(
    ui: &mut egui::Ui,
    state: &mut AppState,
    runtime: &RuntimeHandle,
    pal: &ZaloPalette,
) {
    let lang = state.settings.ui_language.clone();
    let Some(banner) = state.conv_list_banner.as_mut() else {
        return;
    };
    if banner.dismissed || banner.title.trim().is_empty() {
        return;
    }

    let mut open_url: Option<String> = None;
    let mut dismissed_now = false;
    let frame_resp = Frame::new()
        .fill(pal.selected_bg)
        .inner_margin(Margin::symmetric(12, 6))
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.horizontal(|ui| {
                ui.spacing_mut().item_spacing.x = 6.0;
                let has_action = normalize_open_url(&banner.action_url).is_some();
                let title_w = (ui.available_width() - 26.0).max(60.0);
                let title_text = if has_action {
                    theme::semibold(&banner.title, 12.0, pal.accent_blue)
                } else {
                    theme::regular(&banner.title, 12.0, pal.text_primary)
                };
                let title_resp = ui.add_sized(
                    Vec2::new(title_w, 20.0),
                    Label::new(title_text)
                        .sense(if has_action { Sense::click() } else { Sense::hover() })
                        .selectable(false)
                        .truncate(),
                );
                if has_action
                    && title_resp
                        .on_hover_cursor(CursorIcon::PointingHand)
                        .on_hover_text(&banner.action_url)
                        .clicked()
                {
                    open_url = normalize_open_url(&banner.action_url);
                }

                if icons::icon_button(
                    ui,
                    Vec2::splat(20.0),
                    10.5,
                    IconKind::Close,
                    pal.text_secondary,
                    Color32::TRANSPARENT,
                    pal.hover_bg,
                    pal.selected_bg,
                    false,
                    6.0,
                    tr(&lang, "Đóng thông báo"),
                )
                .clicked()
                {
                    dismissed_now = true;
                }
            });
        });

    if dismissed_now {
        banner.dismissed = true;
    }
    if let Some(url) = open_url {
        crate::ui::open_url_in_app_or_browser(ui.ctx(), state, runtime, &url);
    }
    ui.painter().hline(
        frame_resp.response.rect.x_range(),
        frame_resp.response.rect.bottom(),
        Stroke::new(1.0, pal.divider),
    );
}

fn draw_offline_queue_banner(
    ui: &mut egui::Ui,
    state: &AppState,
    runtime: &RuntimeHandle,
    pal: &ZaloPalette,
) {
    if state.offline_queue_count == 0 {
        return;
    }
    let lang = state.settings.ui_language.as_str();
    let count = state.offline_queue_count;
    let banner_resp = Frame::new()
        .fill(pal.pin_banner_bg)
        .inner_margin(Margin::symmetric(12, 5))
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.allocate_ui_with_layout(
                Vec2::new(ui.available_width(), 26.0),
                Layout::right_to_left(Align::Center),
                |ui| {
                    ui.spacing_mut().item_spacing.x = 6.0;
                    if theme::action_button(
                        ui,
                        true,
                        egui::Button::new(theme::semibold(
                            tr(lang, "Gửi lại tất cả"),
                            11.5,
                            pal.pin_amber,
                        ))
                        .fill(pal.card_bg)
                        .stroke(Stroke::new(1.0, pal.pin_amber))
                        .corner_radius(CornerRadius::same(6))
                        .min_size(Vec2::new(0.0, 24.0)),
                    )
                    .clicked()
                    {
                        runtime.send(UiCommand::RetryAllFailedMessages);
                    }
                    let rem_w = ui.available_width().max(60.0);
                    ui.allocate_ui_with_layout(
                        Vec2::new(rem_w, 24.0),
                        Layout::left_to_right(Align::Center),
                        |ui| {
                            ui.add(
                                Label::new(theme::semibold(
                                    format!(
                                        "{count} {}",
                                        tr(lang, "tin nhắn đang chờ gửi lại")
                                    ),
                                    12.0,
                                    pal.pin_amber,
                                ))
                                .selectable(false)
                                .truncate(),
                            );
                        },
                    );
                },
            );
        });
    ui.painter().hline(
        banner_resp.response.rect.x_range(),
        banner_resp.response.rect.bottom(),
        Stroke::new(1.0, pal.divider),
    );
}

fn draw_ws_status_banner(
    ui: &mut egui::Ui,
    state: &AppState,
    runtime: &RuntimeHandle,
    pal: &ZaloPalette,
) {
    let lang = state.settings.ui_language.as_str();
    let (bg, accent, label, show_reconnect, is_connecting) = match state.ws_status {
        WsConnectionStatus::Connected => return,
        WsConnectionStatus::Connecting => (
            pal.pin_banner_bg,
            pal.pin_amber,
            tr(lang, "Đang kết nối lại..."),
            false,
            true,
        ),
        WsConnectionStatus::Disconnected => (
            pal.danger_banner_bg,
            pal.danger_red,
            tr(lang, "Mất kết nối máy chủ"),
            true,
            false,
        ),
        WsConnectionStatus::DuplicateConnection => (
            pal.danger_banner_bg,
            pal.danger_red,
            tr(lang, "Đăng nhập ở nơi khác"),
            true,
            false,
        ),
    };

    let banner_resp = Frame::new()
        .fill(bg)
        .inner_margin(Margin::symmetric(12, 5))
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.allocate_ui_with_layout(
                Vec2::new(ui.available_width(), 26.0),
                Layout::right_to_left(Align::Center),
                |ui| {
                ui.spacing_mut().item_spacing.x = 6.0;
                if show_reconnect
                    && theme::action_button(
                        ui,
                        true,
                        egui::Button::new(theme::semibold(tr(lang, "Kết nối lại"), 11.5, accent))
                            .fill(pal.card_bg)
                            .stroke(Stroke::new(1.0, accent))
                            .corner_radius(CornerRadius::same(6))
                            .min_size(Vec2::new(0.0, 24.0)),
                    )
                    .clicked()
                {
                    runtime.send(UiCommand::ReconnectWs);
                }

                let rem_w = ui.available_width().max(60.0);
                ui.allocate_ui_with_layout(
                    Vec2::new(rem_w, 24.0),
                    Layout::left_to_right(Align::Center),
                    |ui| {
                        ui.spacing_mut().item_spacing.x = 6.0;
                        let (ind_r, _) = ui.allocate_exact_size(Vec2::splat(14.0), Sense::hover());
                        if is_connecting {
                            ui.put(
                                Rect::from_center_size(ind_r.center(), Vec2::splat(12.0)),
                                egui::Spinner::new().size(12.0).color(accent),
                            );
                        } else {
                            ui.painter().circle_filled(ind_r.center(), 6.5, accent);
                            ui.painter().text(
                                ind_r.center(),
                                Align2::CENTER_CENTER,
                                "!",
                                FontId::new(
                                    theme::scaled_size(10.0),
                                    FontFamily::Name(FONT_BOLD.into()),
                                ),
                                bg,
                            );
                        }
                        ui.add(
                            Label::new(theme::semibold(label, 12.0, accent))
                                .selectable(false)
                                .truncate(),
                        );
                    },
                );
            });
        });

    ui.painter().hline(
        banner_resp.response.rect.x_range(),
        banner_resp.response.rect.bottom(),
        Stroke::new(1.0, pal.divider),
    );
}

fn draw_recent_searches_section(
    ui: &mut egui::Ui,
    state: &mut AppState,
    runtime: &RuntimeHandle,
    pal: &ZaloPalette,
) {
    let items = state.recent_searches.clone();
    if items.is_empty() {
        return;
    }

    let lang = state.settings.ui_language.clone();
    let sec_resp = Frame::new()
        .inner_margin(Margin::symmetric(12, 8))
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.allocate_ui_with_layout(
                Vec2::new(ui.available_width(), 26.0),
                Layout::right_to_left(Align::Center),
                |ui| {
                if theme::action_button(
                    ui,
                    true,
                    egui::Button::new(
                        RichText::new(tr(&lang, "Xóa lịch sử"))
                            .size(theme::scaled_size(12.0).min(13.5))
                            .color(pal.accent_blue),
                    )
                    .fill(Color32::TRANSPARENT)
                    .stroke(Stroke::NONE)
                    .min_size(Vec2::new(0.0, 24.0)),
                )
                .clicked()
                {
                    state.recent_searches.clear();
                    runtime.send(UiCommand::ClearRecentSearches);
                    ui.ctx()
                        .data_mut(|d| d.insert_temp(recent_searches_open_id(), false));
                }
                let rem_w = ui.available_width().max(80.0);
                ui.allocate_ui_with_layout(
                    Vec2::new(rem_w, 20.0),
                    Layout::left_to_right(Align::Center),
                    |ui| {
                        ui.add(
                            Label::new(theme::semibold(
                                tr(&lang, "Tìm kiếm gần đây"),
                                12.5,
                                pal.text_secondary,
                            ))
                            .selectable(false)
                            .truncate(),
                        );
                    },
                );
            });

            ui.add_space(6.0);
            let max_chip_w = ui.available_width().max(80.0);
            ui.horizontal_wrapped(|ui| {
                ui.spacing_mut().item_spacing = Vec2::splat(6.0);
                for q in items {
                    let chip_font = theme::scaled_size(12.0).min(13.5);
                    let mut job = LayoutJob::single_section(
                        q.clone(),
                        TextFormat {
                            font_id: FontId::proportional(chip_font),
                            color: pal.text_primary,
                            ..Default::default()
                        },
                    );
                    job.wrap = egui::text::TextWrapping {
                        max_width: (max_chip_w - 20.0).max(40.0),
                        max_rows: 1,
                        break_anywhere: true,
                        overflow_character: Some('…'),
                    };
                    let galley = ui.fonts_mut(|f| f.layout_job(job));
                    let chip_w = (galley.size().x + 18.0).min(max_chip_w).max(36.0);
                    let (chip_rect, chip_resp) =
                        ui.allocate_exact_size(Vec2::new(chip_w, 24.0), Sense::click());
                    if ui.is_rect_visible(chip_rect) {
                        let fill = if chip_resp.hovered() {
                            pal.hover_bg
                        } else {
                            pal.input_bg
                        };
                        ui.painter().rect(
                            chip_rect,
                            CornerRadius::same(12),
                            fill,
                            Stroke::new(1.0, pal.border),
                            StrokeKind::Inside,
                        );
                        ui.painter().galley(
                            Pos2::new(
                                chip_rect.left() + 9.0,
                                chip_rect.center().y - galley.size().y * 0.5,
                            ),
                            galley,
                            pal.text_primary,
                        );
                    }
                    if chip_resp
                        .on_hover_cursor(CursorIcon::PointingHand)
                        .clicked()
                    {
                        let (from_ts, to_ts) = active_custom_search_ts(ui.ctx());
                        state.conv_search = q.clone();
                        state.global_search_query = q.clone();
                        state.global_search_phone_result = None;
                        runtime.send(UiCommand::SearchMessagesAdvanced {
                            query: q,
                            thread: None,
                            sender_uid: None,
                            date_filter: state.search_date_filter,
                            type_filter: state.search_type_filter,
                            from_ts,
                            to_ts,
                        });
                        ui.ctx().memory_mut(|m| {
                            m.request_focus(egui::Id::unique("zalo_global_search"));
                        });
                        ui.ctx()
                            .data_mut(|d| d.insert_temp(recent_searches_open_id(), false));
                    }
                }
            });
        });

    ui.ctx().data_mut(|d| {
        d.insert_temp(recent_searches_open_id(), true);
        d.insert_temp(recent_searches_rect_id(), sec_resp.response.rect);
    });
    ui.painter().hline(
        sec_resp.response.rect.x_range(),
        sec_resp.response.rect.bottom(),
        Stroke::new(1.0, pal.divider),
    );
}

fn draw_hidden_locked_state(ui: &mut egui::Ui, state: &mut AppState, pal: &ZaloPalette) {
    let lang = state.settings.ui_language.clone();
    ui.add_space(40.0);
    ui.vertical_centered(|ui| {
        let (icon_rect, _) = ui.allocate_exact_size(Vec2::splat(36.0), Sense::hover());
        icons::paint_icon(
            ui.painter(),
            icon_rect.center(),
            26.0,
            IconKind::Lock,
            pal.hidden_lock_accent,
        );
        ui.add_space(8.0);
        ui.label(theme::semibold(
            tr(&lang, "Trò chuyện ẩn đang được khóa"),
            13.5,
            pal.text_primary,
        ));
        ui.add_space(4.0);
        ui.label(theme::regular(
            tr(&lang, "Nhập mã PIN gồm 4 chữ số để xem các hội thoại đã ẩn"),
            12.0,
            pal.text_muted,
        ));
        ui.add_space(12.0);
        if ui
            .add(
                egui::Button::new(theme::semibold(
                    tr(&lang, "Mở khóa ngay"),
                    12.5,
                    Color32::WHITE,
                ))
                .fill(pal.primary_btn_bg)
                .corner_radius(CornerRadius::same(8)),
            )
            .on_hover_cursor(CursorIcon::PointingHand)
            .clicked()
        {
            state.modal = ModalKind::HiddenUnlockPrompt {
                pin_input: String::new(),
                error: None,
            };
        }
    });
}

fn draw_empty_groups_footer(
    ui: &mut egui::Ui,
    state: &mut AppState,
    runtime: &RuntimeHandle,
    pal: &ZaloPalette,
    empty_group_indices: &[usize],
) {
    let lang = state.settings.ui_language.clone();
    ui.add_space(6.0);
    let avail_w = ui.available_width();
    let (hdr_rect, hdr_resp) = ui.allocate_exact_size(Vec2::new(avail_w, 34.0), Sense::click());
    if ui.is_rect_visible(hdr_rect) {
        if hdr_resp.hovered() {
            ui.painter().rect_filled(
                hdr_rect.shrink2(Vec2::new(6.0, 1.0)),
                CornerRadius::same(6),
                pal.hover_bg,
            );
        }
        let inner = hdr_rect.shrink2(Vec2::new(14.0, 0.0));
        let mut hdr_ui = ui.new_child(
            UiBuilder::new()
                .max_rect(inner)
                .layout(Layout::right_to_left(Align::Center)),
        );
        let (chev_rect, _) = hdr_ui.allocate_exact_size(Vec2::splat(16.0), Sense::hover());
        icons::paint_icon(
            hdr_ui.painter(),
            chev_rect.center(),
            12.0,
            if state.empty_groups_expanded {
                IconKind::ChevronDown
            } else {
                IconKind::ChevronRight
            },
            pal.text_muted,
        );
        let rem_w = hdr_ui.available_width().max(60.0);
        hdr_ui.allocate_ui_with_layout(
            Vec2::new(rem_w, 34.0),
            Layout::left_to_right(Align::Center),
            |ui| {
                ui.add(
                    Label::new(theme::regular(
                        format!(
                            "{} ({})",
                            tr(&lang, "Nhóm chưa có tin nhắn gần đây"),
                            empty_group_indices.len()
                        ),
                        12.5,
                        pal.text_secondary,
                    ))
                    .selectable(false)
                    .truncate(),
                );
            },
        );
    }
    if hdr_resp.on_hover_cursor(CursorIcon::PointingHand).clicked() {
        state.empty_groups_expanded = !state.empty_groups_expanded;
    }

    if state.empty_groups_expanded {
        let row_h = conv_row_height();
        let row_avail_w = ui.available_width();
        for &idx in empty_group_indices {
            let expected_rect =
                Rect::from_min_size(ui.cursor().min, Vec2::new(row_avail_w, row_h));
            let visible = ui.is_rect_visible(expected_rect.expand(row_h));
            let (thread_id, thread_type_val) = {
                let conv = &state.conversations[idx];
                (conv.thread_id.clone(), conv.thread_type)
            };
            ui.push_id(("empty_grp", &thread_id, thread_type_val), |ui| {
                if !visible {
                    ui.allocate_space(Vec2::new(row_avail_w, row_h));
                    return;
                }
                let conv = state.conversations[idx].clone();
                draw_conversation_row(ui, state, runtime, pal, &conv);
            });
        }
    }
}

fn draw_search_header(
    ui: &mut egui::Ui,
    state: &mut AppState,
    runtime: &RuntimeHandle,
    pal: &ZaloPalette,
) -> SearchHeaderState {
    let mut search_has_focus = false;
    let mut enter_submitted = false;
    ui.allocate_ui_with_layout(
        Vec2::new(ui.available_width(), 64.0),
        Layout::left_to_right(Align::Center),
        |ui| {
            Frame::new()
                .inner_margin(Margin::symmetric(12, 16))
                .show(ui, |ui| {
                    ui.horizontal_centered(|ui| {
                        let avail_w = ui.available_width();
                        let gap = if avail_w < 275.0 { 4.0 } else { 5.0 };
                        ui.spacing_mut().item_spacing.x = gap;
                        let btn_size = if avail_w < 275.0 { 28.0 } else { 30.0 };
                        let search_w = (avail_w - btn_size * 3.0 - gap * 3.0).max(80.0);

                        Frame::new()
                            .fill(pal.input_bg)
                            .corner_radius(CornerRadius::same(16))
                            .stroke(Stroke::new(1.0, pal.border))
                            .inner_margin(Margin::symmetric(10, 4))
                            .show(ui, |ui| {
                                ui.set_width((search_w - 20.0).max(40.0));
                                ui.set_height(24.0);
                                ui.horizontal_centered(|ui| {
                                    ui.spacing_mut().item_spacing.x = 6.0;
                                    let (icon_rect, _) =
                                        ui.allocate_exact_size(Vec2::splat(16.0), Sense::hover());
                                    icons::paint_icon(
                                        ui.painter(),
                                        icon_rect.center(),
                                        15.0,
                                        IconKind::Search,
                                        pal.text_muted,
                                    );

                                    let lang = state.settings.ui_language.clone();
                                    let clear_reserved =
                                        if state.conv_search.is_empty() { 0.0 } else { 26.0 };
                                    let edit_w = (ui.available_width() - clear_reserved).max(32.0);
                                    let search_resp = ui.add(
                                        egui::TextEdit::singleline(&mut state.conv_search)
                                            .id(egui::Id::unique("zalo_global_search"))
                                            .frame(Frame::NONE)
                                            .hint_text(tr(&lang, "Tìm kiếm"))
                                            .desired_width(edit_w),
                                    );
                                    let enter_hit = ui.input(|i| i.key_pressed(egui::Key::Enter));
                                    enter_submitted = enter_hit
                                        && (search_resp.has_focus() || search_resp.lost_focus());
                                    search_has_focus = search_resp.has_focus()
                                        || (search_resp.lost_focus() && enter_hit);

                                    let synced_id = recent_searches_synced_uid_id();
                                    if state.auth_phase != AuthPhase::Authenticated {
                                        ui.ctx().data_mut(|d| d.remove::<String>(synced_id));
                                    } else if search_resp.has_focus()
                                        && state.conv_search.trim().is_empty()
                                    {
                                        let already_synced = ui
                                            .ctx()
                                            .data(|d| d.get_temp::<String>(synced_id))
                                            .is_some_and(|uid| uid == state.self_uid);
                                        if !already_synced && !state.self_uid.is_empty() {
                                            ui.ctx().data_mut(|d| {
                                                d.insert_temp(synced_id, state.self_uid.clone());
                                            });
                                            runtime.send(UiCommand::SyncRecentSearchesCloud);
                                        }
                                    }

                                    if search_resp.has_focus()
                                        && state.conv_search.is_empty()
                                        && ui.input(|i| i.key_pressed(egui::Key::Escape))
                                    {
                                        search_resp.surrender_focus();
                                        search_has_focus = false;
                                    }

                                    if !state.conv_search.is_empty()
                                        && icons::icon_button(
                                            ui,
                                            Vec2::splat(24.0),
                                            12.0,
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
                                        clear_global_search(state);
                                    }

                                    let trimmed = state.conv_search.trim().to_string();
                                    let is_pin_candidate = trimmed.len() == 4
                                        && trimmed.chars().all(|c| c.is_ascii_digit());
                                    let pin_matches = is_pin_candidate
                                        && state
                                            .hidden_pin_md5
                                            .as_deref()
                                            .is_some_and(|pin_md5| {
                                                md5_hex(trimmed.as_bytes()) == pin_md5
                                            });
                                    let now_ms = Utc::now().timestamp_millis();
                                    let prev_unlocked_id =
                                        egui::Id::unique("conv_list_prev_hidden_unlocked");
                                    let prev_unlocked = ui
                                        .data(|d| d.get_temp::<bool>(prev_unlocked_id))
                                        .unwrap_or(false);
                                    let now_unlocked = state.is_hidden_unlocked(now_ms);
                                    ui.data_mut(|d| d.insert_temp(prev_unlocked_id, now_unlocked));

                                    if pin_matches {
                                        if !now_unlocked && (search_resp.changed() || enter_hit) {
                                            runtime.send(UiCommand::UnlockHiddenChats(
                                                trimmed.clone(),
                                            ));
                                            state.conv_filter = ConvFilter::Hidden;
                                            clear_global_search(state);
                                            search_resp.surrender_focus();
                                        } else if !prev_unlocked && now_unlocked {
                                            state.conv_filter = ConvFilter::Hidden;
                                            clear_global_search(state);
                                            search_resp.surrender_focus();
                                        }
                                    }

                                    let active_trimmed = state.conv_search.trim().to_string();
                                    let active_pin_matches = active_trimmed.len() == 4
                                        && active_trimmed.chars().all(|c| c.is_ascii_digit())
                                        && state.hidden_pin_md5.as_deref().is_some_and(|pin_md5| {
                                            md5_hex(active_trimmed.as_bytes()) == pin_md5
                                        });
                                    let has_hidden_pin = state.hidden_pin_md5.is_some();
                                    if should_dispatch_sidebar_global_search(
                                        has_hidden_pin,
                                        active_pin_matches,
                                        &active_trimmed,
                                    ) {
                                        if search_resp.changed()
                                            || state.global_search_query != active_trimmed
                                        {
                                            let (from_ts, to_ts) =
                                                active_custom_search_ts(ui.ctx());
                                            state.global_search_query = active_trimmed.clone();
                                            if state
                                                .global_search_phone_result
                                                .as_ref()
                                                .is_some_and(|(q, _)| q != &active_trimmed)
                                            {
                                                state.global_search_phone_result = None;
                                            }
                                            runtime.send(UiCommand::SearchMessagesAdvanced {
                                                query: active_trimmed,
                                                thread: None,
                                                sender_uid: None,
                                                date_filter: state.search_date_filter,
                                                type_filter: state.search_type_filter,
                                                from_ts,
                                                to_ts,
                                            });
                                        }
                                    } else if !state.global_search_query.is_empty()
                                        || !state.global_search_messages.is_empty()
                                        || !state.global_search_files.is_empty()
                                        || !state.global_search_links.is_empty()
                                        || state.global_search_phone_result.is_some()
                                    {
                                        state.global_search_query.clear();
                                        state.global_search_messages.clear();
                                        state.global_search_files.clear();
                                        state.global_search_links.clear();
                                        state.global_search_phone_result = None;
                                    }
                                });
                            });

                        let lang = state.settings.ui_language.clone();
                        let add_friend_tip = tr(&lang, "Thêm bạn");
                        let add_friend_resp = icons::icon_button(
                            ui,
                            Vec2::splat(btn_size),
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
                            state.modal = ModalKind::AddFriend {
                                phone: String::new(),
                                searching: false,
                                result: None,
                                greeting: tr(&lang, "Xin chào, kết bạn với mình nhé!").to_string(),
                                error: None,
                            };
                        }

                        let create_grp_tip = tr(&lang, "Tạo nhóm");
                        let create_grp_resp = icons::icon_button(
                            ui,
                            Vec2::splat(btn_size),
                            17.0,
                            IconKind::GroupPlus,
                            pal.text_secondary,
                            Color32::TRANSPARENT,
                            pal.hover_bg,
                            pal.selected_bg,
                            false,
                            8.0,
                            create_grp_tip,
                        );
                        create_grp_resp.widget_info(|| {
                            egui::WidgetInfo::labeled(egui::Role::Button, true, create_grp_tip)
                        });
                        if create_grp_resp.clicked() {
                            state.modal = ModalKind::CreateGroup {
                                name: String::new(),
                                search: String::new(),
                                selected_uids: HashSet::new(),
                                avatar_path: None,
                                error: None,
                            };
                        }

                        let qr_tip = tr(&lang, "Quét mã QR");
                        let qr_resp = icons::icon_button(
                            ui,
                            Vec2::splat(btn_size),
                            17.0,
                            IconKind::QrScan,
                            pal.text_secondary,
                            Color32::TRANSPARENT,
                            pal.hover_bg,
                            pal.selected_bg,
                            matches!(state.modal, ModalKind::QrScanner),
                            8.0,
                            qr_tip,
                        );
                        qr_resp.widget_info(|| {
                            egui::WidgetInfo::labeled(egui::Role::Button, true, qr_tip)
                        });
                        if qr_resp.clicked() {
                            state.modal = ModalKind::QrScanner;
                        }
                    });
                });
        },
    );
    SearchHeaderState {
        has_focus: search_has_focus,
        enter_submitted,
    }
}

fn draw_filter_tabs(
    ui: &mut egui::Ui,
    state: &mut AppState,
    runtime: &RuntimeHandle,
    pal: &ZaloPalette,
) {
    let mut extra_filter = ui
        .ctx()
        .data(|d| d.get_temp::<ConvExtraFilter>(conv_extra_filter_id()).unwrap_or_default());
    if !state.settings.archived_chat_status {
        if state.conv_filter == ConvFilter::Other {
            state.conv_filter = ConvFilter::Priority;
        }
        if extra_filter == ConvExtraFilter::AllCombined {
            extra_filter = ConvExtraFilter::None;
        }
    }
    let now_ms = Utc::now().timestamp_millis();
    let hidden_unlocked = state.is_hidden_unlocked(now_ms);
    let more_popup_id = ui.make_persistent_id("conv_filter_more_popup");
    let more_popup_open = Popup::is_id_open(ui.ctx(), more_popup_id);
    let archived_enabled = state.settings.archived_chat_status;

    let mut has_unread = false;
    let mut unread_count = 0_i32;
    let mut other_unread = 0_i32;
    let mut groups_unread = 0_i32;
    let mut strangers_unread = 0_i32;
    let mut hidden_unread = 0_i32;
    let mut oa_unread = 0_i32;
    let mut mentions_unread = 0_i64;
    for c in &state.conversations {
        if conv_matches_filter(state, c, ConvFilter::Unread, hidden_unlocked) {
            has_unread = true;
            if !c.is_muted {
                unread_count = unread_count.saturating_add(c.unread_count.max(0));
            }
        }
        if archived_enabled
            && !c.is_muted
            && c.unread_count > 0
            && conv_matches_filter(state, c, ConvFilter::Other, hidden_unlocked)
        {
            other_unread = other_unread.saturating_add(c.unread_count.max(0));
        }
        if more_popup_open {
            if !c.is_hidden && c.thread_type == thread_type::GROUP && c.unread_mentions > 0 {
                mentions_unread += c.unread_mentions.max(0);
            }
            if c.unread_count > 0 && !c.is_muted {
                let count = c.unread_count.max(0);
                if conv_matches_filter(state, c, ConvFilter::Groups, hidden_unlocked) {
                    groups_unread = groups_unread.saturating_add(count);
                }
                if conv_matches_filter(state, c, ConvFilter::Strangers, hidden_unlocked) {
                    strangers_unread = strangers_unread.saturating_add(count);
                }
                if hidden_unlocked
                    && conv_matches_filter(state, c, ConvFilter::Hidden, hidden_unlocked)
                {
                    hidden_unread = hidden_unread.saturating_add(count);
                }
                if !c.is_hidden && conv_is_oa(ui.ctx(), state, c) {
                    oa_unread = oa_unread.saturating_add(count);
                }
            }
        }
    }
    let mentions_unread: i32 = i32::try_from(mentions_unread).unwrap_or(i32::MAX);

    let active_labels = sync_and_prune_selected_labels(state);
    let active_label = if active_labels.len() == 1 {
        Some(active_labels[0].clone())
    } else {
        None
    };

    let panel_w = ui.available_width();
    let horiz_pad = if panel_w < 285.0 { 10 } else { 12 };
    let max_bar_font = if panel_w < 285.0 {
        12.0
    } else if panel_w < 315.0 {
        13.5
    } else {
        15.5
    };
    let tab_px = theme::scaled_size(12.5).min(max_bar_font);
    let dropdown_px = theme::scaled_size(12.0).min(max_bar_font - 0.5);

    let lang = state.settings.ui_language.clone();
    let dark = theme::resolve_dark_mode(state.theme);
    Frame::new()
        .inner_margin(Margin::symmetric(horiz_pad, 4))
        .show(ui, |ui| {
            let icon_box = 24.0;
            let mut active_tab_rect: Option<Rect> = None;
            ui.spacing_mut().button_padding = Vec2::new(4.0, 2.0);
            ui.horizontal_wrapped(|ui| {
                ui.spacing_mut().item_spacing = Vec2::new(if panel_w < 285.0 { 5.0 } else { 8.0 }, 4.0);

                let pri_selected = extra_filter == ConvExtraFilter::None
                    && state.conv_filter == ConvFilter::Priority;
                let pri_resp = filter_tab(ui, pal, tr(&lang, "Ưu tiên"), pri_selected, tab_px);
                if pri_selected {
                    active_tab_rect = Some(pri_resp.rect);
                }
                if pri_resp.clicked() {
                    state.conv_filter = ConvFilter::Priority;
                    extra_filter = ConvExtraFilter::None;
                }

                if state.settings.archived_chat_status {
                    let other_base = tr(&lang, "Khác");
                    let other_label = if other_unread > 99 {
                        format!("{other_base} (99+)")
                    } else if other_unread > 0 {
                        format!("{other_base} ({other_unread})")
                    } else {
                        other_base.to_string()
                    };
                    let other_selected = extra_filter == ConvExtraFilter::None
                        && state.conv_filter == ConvFilter::Other;
                    let mut other_resp =
                        filter_tab(ui, pal, &other_label, other_selected, tab_px);
                    if other_selected {
                        active_tab_rect = Some(other_resp.rect);
                    }
                    if other_unread > 0 {
                        other_resp = other_resp.on_hover_text(format!(
                            "{} ({other_unread} {})",
                            tr(&lang, "Hội thoại khác"),
                            tr(&lang, "tin chưa đọc")
                        ));
                    }
                    if other_resp.clicked() {
                        state.conv_filter = ConvFilter::Other;
                        extra_filter = ConvExtraFilter::None;
                    }

                    let all_selected = extra_filter == ConvExtraFilter::AllCombined;
                    let all_resp = filter_tab(ui, pal, tr(&lang, "Tất cả"), all_selected, tab_px);
                    if all_selected {
                        active_tab_rect = Some(all_resp.rect);
                    }
                    if all_resp.clicked() {
                        state.conv_filter = ConvFilter::Priority;
                        extra_filter = ConvExtraFilter::AllCombined;
                    }
                }

                let unread_base = tr(&lang, "Chưa đọc");
                let unread_label = if unread_count > 99 {
                    format!("{unread_base} (99+)")
                } else if unread_count > 0 {
                    format!("{unread_base} ({unread_count})")
                } else {
                    unread_base.to_string()
                };
                let unread_selected =
                    extra_filter == ConvExtraFilter::None && state.conv_filter == ConvFilter::Unread;
                let unread_resp =
                    filter_tab(ui, pal, &unread_label, unread_selected, tab_px);
                if unread_selected {
                    active_tab_rect = Some(unread_resp.rect);
                }
                if unread_resp.clicked() {
                    state.conv_filter = ConvFilter::Unread;
                    extra_filter = ConvExtraFilter::None;
                }

                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    ui.spacing_mut().item_spacing.x = if panel_w < 285.0 { 3.0 } else { 5.0 };

                    let secondary_active = matches!(
                        extra_filter,
                        ConvExtraFilter::Oa | ConvExtraFilter::Mentions
                    ) || (extra_filter == ConvExtraFilter::None
                        && matches!(
                            state.conv_filter,
                            ConvFilter::Groups | ConvFilter::Strangers | ConvFilter::Hidden
                        ));
                    let more_tip = tr(&lang, "Tùy chọn lọc");
                    let more_resp = icons::icon_button(
                        ui,
                        Vec2::splat(icon_box),
                        14.0,
                        IconKind::MoreHorizontal,
                        if secondary_active {
                            pal.accent_blue
                        } else {
                            pal.text_secondary
                        },
                        if secondary_active {
                            pal.selected_bg
                        } else {
                            Color32::TRANSPARENT
                        },
                        pal.hover_bg,
                        pal.selected_bg,
                        secondary_active,
                        6.0,
                        more_tip,
                    );
                    more_resp.widget_info(|| {
                        egui::WidgetInfo::labeled(egui::Role::Button, true, more_tip)
                    });
                    Popup::menu(&more_resp)
                        .id(more_popup_id)
                        .frame(menu_frame(ui, pal, dark))
                        .width(248.0)
                        .show(|ui| {
                            if label_menu_row_with_badge(
                                ui,
                                pal,
                                None,
                                tr(&lang, "Nhóm"),
                                extra_filter == ConvExtraFilter::None
                                    && state.conv_filter == ConvFilter::Groups,
                                groups_unread,
                            )
                            .clicked()
                            {
                                state.conv_filter = ConvFilter::Groups;
                                extra_filter = ConvExtraFilter::None;
                                ui.close();
                            }
                            if label_menu_row_with_badge(
                                ui,
                                pal,
                                None,
                                tr(&lang, "Tin nhắn từ người lạ"),
                                extra_filter == ConvExtraFilter::None
                                    && state.conv_filter == ConvFilter::Strangers,
                                strangers_unread,
                            )
                            .clicked()
                            {
                                state.conv_filter = ConvFilter::Strangers;
                                extra_filter = ConvExtraFilter::None;
                                ui.close();
                            }
                            if label_menu_row_with_badge(
                                ui,
                                pal,
                                None,
                                tr(&lang, "OA (Official Account)"),
                                extra_filter == ConvExtraFilter::Oa,
                                oa_unread,
                            )
                            .clicked()
                            {
                                state.conv_filter = ConvFilter::Priority;
                                extra_filter = ConvExtraFilter::Oa;
                                ui.close();
                            }
                            if label_menu_row_with_badge(
                                ui,
                                pal,
                                None,
                                tr(&lang, "@Nhắc đến tôi"),
                                extra_filter == ConvExtraFilter::Mentions,
                                mentions_unread,
                            )
                            .clicked()
                            {
                                state.conv_filter = ConvFilter::Priority;
                                extra_filter = ConvExtraFilter::Mentions;
                                ui.close();
                            }
                            if label_menu_row_with_badge(
                                ui,
                                pal,
                                None,
                                tr(&lang, "Trò chuyện ẩn"),
                                extra_filter == ConvExtraFilter::None
                                    && state.conv_filter == ConvFilter::Hidden,
                                hidden_unread,
                            )
                            .clicked()
                            {
                                extra_filter = ConvExtraFilter::None;
                                if state.hidden_pin_md5.is_none() {
                                    state.modal = ModalKind::HiddenPinSetup {
                                        target_thread: None,
                                        pin_input: String::new(),
                                        confirm_pin: String::new(),
                                        is_reset: false,
                                    };
                                } else if !hidden_unlocked {
                                    state.modal = ModalKind::HiddenUnlockPrompt {
                                        pin_input: String::new(),
                                        error: None,
                                    };
                                } else {
                                    state.conv_filter = ConvFilter::Hidden;
                                }
                                ui.close();
                            }

                            ui.separator();

                            if menu_action_row(
                                ui,
                                pal,
                                tr(&lang, "Tin nhắn đã đánh dấu"),
                                true,
                                None,
                            )
                            .clicked()
                            {
                                runtime.send(UiCommand::LoadStarredMessages);
                                state.modal = ModalKind::StarredMessages {
                                    search: String::new(),
                                };
                                ui.close();
                            }
                            if menu_action_row(
                                ui,
                                pal,
                                tr(&lang, "Đánh dấu đã đọc tất cả"),
                                has_unread,
                                None,
                            )
                            .clicked()
                            {
                                runtime.send(UiCommand::MarkAllRead);
                                ui.close();
                            }
                            if menu_action_row(
                                ui,
                                pal,
                                tr(&lang, "Quản lý nhãn phân loại"),
                                true,
                                None,
                            )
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

                            if state.hidden_pin_md5.is_some() && hidden_unlocked {
                                ui.separator();
                                if menu_action_row(
                                    ui,
                                    pal,
                                    tr(&lang, "Khóa lại trò chuyện ẩn"),
                                    true,
                                    Some(pal.hidden_lock_accent),
                                )
                                .clicked()
                                {
                                    state.hidden_unlocked_until_ms = 0;
                                    runtime.send(UiCommand::LockHiddenChats);
                                    if state.conv_filter == ConvFilter::Hidden {
                                        state.conv_filter = ConvFilter::Priority;
                                    }
                                    let selected_is_hidden =
                                        state.selected_thread.as_ref().is_some_and(|sel| {
                                            state.conversations.iter().any(|c| {
                                                c.is_hidden
                                                    && c.thread_id == sel.thread_id
                                                    && c.thread_type == sel.db_type()
                                            })
                                        });
                                    if selected_is_hidden {
                                        state.selected_thread = None;
                                        state.clear_transient_chat_state();
                                    }
                                    ui.close();
                                }
                            }
                        });

                    let label_btn_resp = draw_label_filter_button(
                        ui,
                        pal,
                        &lang,
                        active_label.as_ref(),
                        active_labels.len(),
                        dropdown_px,
                    );

                    let label_crud_id = egui::Id::unique("label_popup_quick_crud");
                    let mut crud = ui
                        .ctx()
                        .data(|d| d.get_temp::<LabelPopupQuickCrud>(label_crud_id).unwrap_or_default());

                    Popup::menu(&label_btn_resp)
                        .frame(menu_frame(ui, pal, dark))
                        .width(276.0)
                        .close_behavior(PopupCloseBehavior::CloseOnClickOutside)
                        .show(|ui| {
                            let is_all = state.selected_label_ids.is_empty();
                            if label_menu_row(ui, pal, None, tr(&lang, "Tất cả phân loại"), is_all)
                                .clicked()
                            {
                                state.selected_label_ids.clear();
                                state.selected_label_filter = None;
                            }

                            let labels = state.labels.clone();
                            if labels.is_empty() {
                                ui.separator();
                                ui.label(theme::regular(
                                    tr(&lang, "Chưa có nhãn phân loại"),
                                    12.5,
                                    pal.text_muted,
                                ));
                            } else {
                                ui.separator();
                                let label_stats: HashMap<String, (usize, i32)> = {
                                    let mut counts: HashMap<String, (usize, i32)> = HashMap::new();
                                    let convs = &state.conversations;
                                    for c in convs {
                                        if c.is_hidden && !hidden_unlocked {
                                            continue;
                                        }
                                        let ids = cached_label_ids_for(
                                            &mut state.conv_label_ids_cache,
                                            c,
                                        );
                                        for lid in ids {
                                            let entry =
                                                counts.entry(lid.clone()).or_insert((0, 0));
                                            entry.0 += 1;
                                            if c.unread_count > 0 && !c.is_muted {
                                                entry.1 += c.unread_count.max(0);
                                            }
                                        }
                                    }
                                    counts
                                };

                                for (idx, lbl) in labels.iter().enumerate() {
                                    let mut selected = state.selected_label_ids.contains(&lbl.id);
                                    let swatch = parse_hex_color(&lbl.color, pal.accent_blue);
                                    let (conv_cnt, unread_cnt) =
                                        label_stats.get(&lbl.id).copied().unwrap_or((0, 0));
                                    let display_lbl = if conv_cnt > 0 {
                                        format!("{} ({})", label_display_text(lbl), conv_cnt)
                                    } else {
                                        label_display_text(lbl)
                                    };

                                    ui.horizontal(|ui| {
                                        ui.spacing_mut().item_spacing.x = 4.0;
                                        if ui.checkbox(&mut selected, "").changed() {
                                            if selected {
                                                if !state.selected_label_ids.contains(&lbl.id) {
                                                    state.selected_label_ids.push(lbl.id.clone());
                                                }
                                            } else {
                                                state.selected_label_ids.retain(|id| id != &lbl.id);
                                            }
                                            state.selected_label_filter =
                                                if state.selected_label_ids.len() == 1 {
                                                    Some(state.selected_label_ids[0].clone())
                                                } else {
                                                    None
                                                };
                                        }
                                        ui.painter().circle_filled(
                                            Pos2::new(ui.cursor().min.x + 5.0, ui.cursor().min.y + 10.0),
                                            4.5,
                                            swatch,
                                        );
                                        ui.add_space(12.0);
                                        let name_w = (ui.available_width() - 96.0).max(60.0);
                                        if ui
                                            .add_sized(
                                                Vec2::new(name_w, 22.0),
                                                Label::new(theme::regular(
                                                    &display_lbl,
                                                    12.5,
                                                    if selected {
                                                        pal.accent_blue
                                                    } else {
                                                        pal.text_primary
                                                    },
                                                ))
                                                .sense(Sense::click())
                                                .selectable(false)
                                                .truncate(),
                                            )
                                            .on_hover_cursor(CursorIcon::PointingHand)
                                            .clicked()
                                        {
                                            if selected {
                                                state.selected_label_ids.retain(|id| id != &lbl.id);
                                            } else {
                                                state.selected_label_ids.push(lbl.id.clone());
                                            }
                                            state.selected_label_filter =
                                                if state.selected_label_ids.len() == 1 {
                                                    Some(state.selected_label_ids[0].clone())
                                                } else {
                                                    None
                                                };
                                        }

                                        if unread_cnt > 0 {
                                            ui.label(theme::semibold(
                                                format!("{unread_cnt}"),
                                                10.5,
                                                pal.unread_badge_bg,
                                            ));
                                        }

                                        if let Ok(lbl_num) = lbl.id.parse::<i64>() {
                                            if idx > 0
                                                && icons::icon_button(
                                                    ui,
                                                    Vec2::splat(18.0),
                                                    10.0,
                                                    IconKind::ArrowUp,
                                                    pal.text_muted,
                                                    Color32::TRANSPARENT,
                                                    pal.hover_bg,
                                                    pal.selected_bg,
                                                    false,
                                                    4.0,
                                                    tr(&lang, "Đẩy lên"),
                                                )
                                                .clicked()
                                            {
                                                let mut order: Vec<(i64, i32)> = labels
                                                    .iter()
                                                    .filter_map(|l| {
                                                        l.id.parse::<i64>().ok().map(|n| (n, 0))
                                                    })
                                                    .collect();
                                                if let Some(pos) =
                                                    order.iter().position(|(id, _)| *id == lbl_num)
                                                    && pos > 0
                                                {
                                                    order.swap(pos, pos - 1);
                                                    for (i, item) in order.iter_mut().enumerate() {
                                                        item.1 = i as i32;
                                                    }
                                                    runtime.send(
                                                        UiCommand::ReorderConversationLabelsV2(order),
                                                    );
                                                }
                                            }
                                            if icons::icon_button(
                                                ui,
                                                Vec2::splat(18.0),
                                                10.0,
                                                IconKind::Edit,
                                                pal.text_muted,
                                                Color32::TRANSPARENT,
                                                pal.hover_bg,
                                                pal.selected_bg,
                                                false,
                                                4.0,
                                                tr(&lang, "Sửa nhãn"),
                                            )
                                            .clicked()
                                            {
                                                crud.creating = false;
                                                crud.editing_id = Some(lbl.id.clone());
                                                crud.text_input = lbl.text.clone();
                                                crud.emoji_input = lbl.emoji.clone();
                                                crud.color_idx = QUICK_LABEL_COLORS
                                                    .iter()
                                                    .position(|c| c.eq_ignore_ascii_case(&lbl.color))
                                                    .unwrap_or(0);
                                            }
                                            if icons::icon_button(
                                                ui,
                                                Vec2::splat(18.0),
                                                10.0,
                                                IconKind::Trash,
                                                pal.danger_red,
                                                Color32::TRANSPARENT,
                                                pal.danger_banner_bg,
                                                pal.danger_banner_bg,
                                                false,
                                                4.0,
                                                tr(&lang, "Xóa nhãn"),
                                            )
                                            .clicked()
                                            {
                                                runtime.send(
                                                    UiCommand::DeleteConversationLabelsV2(vec![
                                                        lbl_num,
                                                    ]),
                                                );
                                                state
                                                    .selected_label_ids
                                                    .retain(|id| id != &lbl.id);
                                                if state.selected_label_filter.as_deref()
                                                    == Some(lbl.id.as_str())
                                                {
                                                    state.selected_label_filter = None;
                                                }
                                            }
                                        }
                                    });
                                }
                            }

                            if crud.creating || crud.editing_id.is_some() {
                                ui.separator();
                                ui.add(
                                    egui::TextEdit::singleline(&mut crud.text_input)
                                        .hint_text(tr(&lang, "Tên nhãn..."))
                                        .desired_width(f32::INFINITY),
                                );
                                ui.add_space(4.0);
                                ui.horizontal(|ui| {
                                    ui.spacing_mut().item_spacing.x = 4.0;
                                    for (ci, hex) in QUICK_LABEL_COLORS.iter().enumerate() {
                                        let c = parse_hex_color(hex, pal.accent_blue);
                                        let (r, resp) =
                                            ui.allocate_exact_size(Vec2::splat(16.0), Sense::click());
                                        ui.painter().circle_filled(r.center(), 6.5, c);
                                        if crud.color_idx == ci {
                                            ui.painter().circle_stroke(
                                                r.center(),
                                                8.0,
                                                Stroke::new(1.5, pal.text_primary),
                                            );
                                        }
                                        if resp
                                            .on_hover_cursor(CursorIcon::PointingHand)
                                            .clicked()
                                        {
                                            crud.color_idx = ci;
                                        }
                                    }
                                });
                                ui.add_space(4.0);
                                ui.horizontal(|ui| {
                                    let can_save = !crud.text_input.trim().is_empty();
                                    if theme::action_button(
                                        ui,
                                        can_save,
                                        egui::Button::new(theme::semibold(
                                            tr(&lang, "Lưu"),
                                            11.5,
                                            Color32::WHITE,
                                        ))
                                        .fill(pal.primary_btn_bg)
                                        .corner_radius(CornerRadius::same(6)),
                                    )
                                    .clicked()
                                    {
                                        let color = QUICK_LABEL_COLORS
                                            .get(crud.color_idx)
                                            .copied()
                                            .unwrap_or("#0068FF")
                                            .to_string();
                                        let text = crud.text_input.trim().to_string();
                                        if let Some(ref edit_id) = crud.editing_id {
                                            let offset = labels
                                                .iter()
                                                .position(|l| &l.id == edit_id)
                                                .unwrap_or(0)
                                                as i32;
                                            runtime.send(UiCommand::UpdateConversationLabelV2 {
                                                id: edit_id.clone(),
                                                text,
                                                color,
                                                emoji: crud.emoji_input.trim().to_string(),
                                                offset,
                                                add: Vec::new(),
                                                remove: Vec::new(),
                                            });
                                        } else {
                                            runtime.send(UiCommand::AddConversationLabelV2 {
                                                text,
                                                color,
                                                emoji: crud.emoji_input.trim().to_string(),
                                                add: Vec::new(),
                                            });
                                        }
                                        crud = LabelPopupQuickCrud::default();
                                    }
                                    if ui.button(tr(&lang, "Hủy")).clicked() {
                                        crud = LabelPopupQuickCrud::default();
                                    }
                                });
                            }

                            ui.separator();
                            if menu_action_row(
                                ui,
                                pal,
                                tr(&lang, "+ Tạo nhãn nhanh"),
                                true,
                                Some(pal.accent_blue),
                            )
                            .clicked()
                            {
                                crud.creating = true;
                                crud.editing_id = None;
                                crud.text_input.clear();
                                crud.emoji_input.clear();
                            }
                            if menu_action_row(
                                ui,
                                pal,
                                tr(&lang, "Quản lý nhãn phân loại"),
                                true,
                                Some(pal.text_secondary),
                            )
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
                    ui.ctx().data_mut(|d| d.insert_temp(label_crud_id, crud));
                });
            });
            if let Some(active_rect) = active_tab_rect {
                let (slide_l, slide_r) = motion::slide_range(
                    ui.ctx(),
                    egui::Id::unique("conv_filter_tab_line"),
                    active_rect.left(),
                    active_rect.right(),
                    motion::DUR_TAB_SLIDE,
                );
                ui.painter().hline(
                    slide_l..=slide_r,
                    active_rect.bottom() - 1.0,
                    Stroke::new(2.0, pal.accent_blue),
                );
            }
        });

    let secondary_filter_info: Option<(&str, Color32)> = match extra_filter {
        ConvExtraFilter::Oa => Some((tr(&lang, "Official Account"), pal.accent_blue)),
        ConvExtraFilter::Mentions => Some((tr(&lang, "@Nhắc đến tôi"), pal.accent_blue)),
        ConvExtraFilter::AllCombined | ConvExtraFilter::None => match state.conv_filter {
            ConvFilter::Groups => Some((tr(&lang, "Nhóm"), pal.accent_blue)),
            ConvFilter::Strangers => Some((tr(&lang, "Tin nhắn từ người lạ"), pal.accent_blue)),
            ConvFilter::Hidden => Some((tr(&lang, "Trò chuyện ẩn"), pal.hidden_lock_accent)),
            ConvFilter::Priority | ConvFilter::Other | ConvFilter::Unread => None,
        },
    };

    if secondary_filter_info.is_some() || !active_labels.is_empty() {
        Frame::new()
            .inner_margin(Margin {
                left: horiz_pad,
                right: horiz_pad,
                top: 2,
                bottom: 6,
            })
            .show(ui, |ui| {
                ui.horizontal_wrapped(|ui| {
                    ui.spacing_mut().item_spacing = egui::vec2(6.0, 4.0);
                    if let Some((filter_label, accent)) = secondary_filter_info
                        && draw_active_filter_pill(ui, pal, &lang, None, filter_label, accent)
                            .clicked()
                    {
                        state.conv_filter = ConvFilter::Priority;
                        extra_filter = ConvExtraFilter::None;
                    }
                    for lbl in &active_labels {
                        let swatch = parse_hex_color(&lbl.color, pal.accent_blue);
                        let text = label_display_text(lbl);
                        if draw_active_filter_pill(
                            ui,
                            pal,
                            &lang,
                            Some(swatch),
                            &text,
                            pal.text_primary,
                        )
                        .clicked()
                        {
                            state.selected_label_ids.retain(|id| id != &lbl.id);
                            state.selected_label_filter = if state.selected_label_ids.len() == 1 {
                                Some(state.selected_label_ids[0].clone())
                            } else {
                                None
                            };
                        }
                    }
                });
            });
    }

    ui.ctx()
        .data_mut(|d| d.insert_temp(conv_extra_filter_id(), extra_filter));

    let avail = ui.available_rect_before_wrap();
    ui.painter()
        .hline(avail.x_range(), avail.top(), Stroke::new(1.0, pal.divider));
    ui.add_space(1.0);
}

fn draw_label_filter_button(
    ui: &mut egui::Ui,
    pal: &ZaloPalette,
    lang: &str,
    active_label: Option<&ConversationLabel>,
    selected_count: usize,
    dropdown_px: f32,
) -> egui::Response {
    let is_active = selected_count > 0 || active_label.is_some();
    let swatch = active_label.map(|l| parse_hex_color(&l.color, pal.accent_blue));
    let base_lbl = tr(lang, "Phân loại");
    let btn_label = if selected_count > 1 {
        format!("{base_lbl} ({selected_count})")
    } else {
        base_lbl.to_string()
    };
    let label_tip = active_label
        .map(|l| format!("{} {}", tr(lang, "Đang lọc:"), label_display_text(l)))
        .unwrap_or_else(|| {
            if selected_count > 1 {
                format!("{} {selected_count} {}", tr(lang, "Đang lọc"), tr(lang, "phân loại"))
            } else {
                tr(lang, "Lọc theo phân loại").to_string()
            }
        });
    let text_color = if is_active {
        pal.text_primary
    } else {
        pal.text_secondary
    };
    let font_id = if is_active {
        FontId::new(dropdown_px, FontFamily::Name(FONT_SEMIBOLD.into()))
    } else {
        FontId::new(dropdown_px, FontFamily::Proportional)
    };
    let mut job = LayoutJob::single_section(
        btn_label,
        TextFormat {
            font_id,
            color: text_color,
            ..Default::default()
        },
    );
    job.wrap = egui::text::TextWrapping {
        max_width: (ui.available_width() - 48.0).max(40.0),
        max_rows: 1,
        break_anywhere: true,
        overflow_character: Some('…'),
    };
    let galley = ui.fonts_mut(|f| f.layout_job(job));
    let swatch_w = if swatch.is_some() { 13.0 } else { 0.0 };
    let btn_w = (8.0 + swatch_w + galley.size().x + 4.0 + 12.0 + 8.0)
        .min(ui.available_width().max(24.0))
        .max(24.0);
    let (rect, mut resp) = ui.allocate_exact_size(Vec2::new(btn_w, 24.0), Sense::click());
    if ui.is_rect_visible(rect) {
        let fill = if is_active {
            pal.selected_bg
        } else if resp.hovered() {
            pal.hover_bg
        } else {
            Color32::TRANSPARENT
        };
        let stroke = if is_active {
            Stroke::new(1.0, pal.control_border)
        } else {
            Stroke::NONE
        };
        ui.painter()
            .rect(rect, CornerRadius::same(6), fill, stroke, StrokeKind::Inside);
        let mut cursor_x = rect.left() + 8.0;
        if let Some(color) = swatch {
            ui.painter()
                .circle_filled(Pos2::new(cursor_x + 4.0, rect.center().y), 4.0, color);
            cursor_x += 13.0;
        }
        ui.painter().galley(
            Pos2::new(cursor_x, rect.center().y - galley.size().y * 0.5),
            galley,
            text_color,
        );
        icons::paint_icon(
            ui.painter(),
            Pos2::new(rect.right() - 14.0, rect.center().y),
            10.5,
            IconKind::ChevronDown,
            text_color,
        );
        if resp.has_focus() {
            ui.painter().rect_stroke(
                rect.expand(1.0),
                CornerRadius::same(7),
                Stroke::new(2.0, ui.visuals().selection.bg_fill),
                StrokeKind::Outside,
            );
        }
    }
    resp.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Button, true, &label_tip));
    resp = resp
        .on_hover_cursor(CursorIcon::PointingHand)
        .on_hover_text(label_tip);
    resp
}

fn draw_active_filter_pill(
    ui: &mut egui::Ui,
    pal: &ZaloPalette,
    lang: &str,
    swatch: Option<Color32>,
    text: &str,
    accent: Color32,
) -> egui::Response {
    let pill_h = 24.0;
    let font_size = theme::scaled_size(12.0).min(13.5);
    let dot_w = if swatch.is_some() { 13.0 } else { 0.0 };
    let chrome_w = 9.0 + dot_w + 6.0 + 12.0 + 6.0;
    let max_text_w = (ui.available_width() - chrome_w).max(40.0);

    let mut job = LayoutJob::single_section(
        text.to_string(),
        TextFormat {
            font_id: FontId::new(font_size, FontFamily::Name(FONT_SEMIBOLD.into())),
            color: accent,
            ..Default::default()
        },
    );
    job.wrap = egui::text::TextWrapping {
        max_width: max_text_w,
        max_rows: 1,
        break_anywhere: true,
        overflow_character: Some('…'),
    };
    let galley = ui.fonts_mut(|f| f.layout_job(job));
    let pill_w = (chrome_w + galley.size().x).min(ui.available_width()).max(48.0);
    let (rect, resp) = ui.allocate_exact_size(Vec2::new(pill_w, pill_h), Sense::click());
    if ui.is_rect_visible(rect) {
        let fill = if resp.hovered() {
            pal.hover_bg
        } else {
            pal.selected_bg
        };
        ui.painter().rect(
            rect,
            CornerRadius::same(12),
            fill,
            Stroke::new(1.0, pal.border),
            StrokeKind::Inside,
        );
        let mut cursor_x = rect.left() + 9.0;
        if let Some(color) = swatch {
            ui.painter()
                .circle_filled(Pos2::new(cursor_x + 4.0, rect.center().y), 4.0, color);
            cursor_x += 13.0;
        }
        ui.painter().galley(
            Pos2::new(cursor_x, rect.center().y - galley.size().y * 0.5),
            galley,
            accent,
        );
        icons::paint_icon(
            ui.painter(),
            Pos2::new(rect.right() - 12.0, rect.center().y),
            9.5,
            IconKind::Close,
            pal.text_secondary,
        );
    }
    resp.on_hover_cursor(CursorIcon::PointingHand)
        .on_hover_text(tr(lang, "Xóa bộ lọc"))
}

fn menu_action_row(
    ui: &mut egui::Ui,
    pal: &ZaloPalette,
    text: &str,
    enabled: bool,
    color_override: Option<Color32>,
) -> egui::Response {
    let avail_w = ui.available_width().max(180.0);
    let sense = if enabled {
        Sense::click()
    } else {
        Sense::hover()
    };
    let (rect, resp) = ui.allocate_exact_size(Vec2::new(avail_w, 28.0), sense);
    if ui.is_rect_visible(rect) {
        if enabled {
            let hov = motion::hover_t(ui.ctx(), resp.id, resp.hovered());
            let prs = motion::press_t(ui.ctx(), resp.id, resp.is_pointer_button_down_on());
            let hover_fill = motion::lerp_color(Color32::TRANSPARENT, pal.hover_bg, hov);
            let bg = motion::lerp_color(hover_fill, pal.selected_bg, prs * 0.7);
            if bg != Color32::TRANSPARENT {
                ui.painter().rect_filled(rect, CornerRadius::same(4), bg);
            }
            motion::paint_click_ripple(
                ui,
                &resp,
                rect,
                4.0,
                color_override.unwrap_or(pal.accent_blue),
            );
        }
        let fg = if !enabled {
            pal.text_muted
        } else {
            color_override.unwrap_or(pal.text_primary)
        };
        let inner = rect.shrink2(Vec2::new(8.0, 0.0));
        let mut row_ui = ui.new_child(
            UiBuilder::new()
                .max_rect(inner)
                .layout(Layout::left_to_right(Align::Center)),
        );
        row_ui.add(
            Label::new(theme::regular(text, 13.0, fg))
                .selectable(false)
                .truncate(),
        );
    }
    if enabled {
        resp.on_hover_cursor(CursorIcon::PointingHand)
    } else {
        resp
    }
}

fn label_menu_row(
    ui: &mut egui::Ui,
    pal: &ZaloPalette,
    swatch: Option<Color32>,
    text: &str,
    selected: bool,
) -> egui::Response {
    label_menu_row_with_badge(ui, pal, swatch, text, selected, 0)
}

fn label_menu_row_with_badge(
    ui: &mut egui::Ui,
    pal: &ZaloPalette,
    swatch: Option<Color32>,
    text: &str,
    selected: bool,
    badge_count: i32,
) -> egui::Response {
    let avail_w = ui.available_width().max(160.0);
    let (rect, resp) = ui.allocate_exact_size(Vec2::new(avail_w, 28.0), Sense::click());
    if ui.is_rect_visible(rect) {
        let hov = motion::hover_t(ui.ctx(), resp.id, resp.hovered());
        let prs = motion::press_t(ui.ctx(), resp.id, resp.is_pointer_button_down_on());
        let hover_fill = motion::lerp_color(Color32::TRANSPARENT, pal.hover_bg, hov);
        let bg = motion::lerp_color(hover_fill, pal.selected_bg, prs * 0.7);
        if bg != Color32::TRANSPARENT {
            ui.painter().rect_filled(rect, CornerRadius::same(4), bg);
        }
        motion::paint_click_ripple(ui, &resp, rect, 4.0, pal.accent_blue);
        let inner = rect.shrink2(Vec2::new(8.0, 0.0));
        let mut row_ui = ui.new_child(
            UiBuilder::new()
                .max_rect(inner)
                .layout(Layout::left_to_right(Align::Center)),
        );
        row_ui.spacing_mut().item_spacing.x = 8.0;

        if let Some(color) = swatch {
            let (dot_rect, _) = row_ui.allocate_exact_size(Vec2::splat(12.0), Sense::hover());
            row_ui
                .painter()
                .circle_filled(dot_rect.center(), 5.0, color);
        }
        let badge_w = if badge_count > 99 {
            26.0
        } else if badge_count >= 10 {
            21.0
        } else if badge_count > 0 {
            18.0
        } else {
            0.0
        };
        let badge_reserve = if badge_count > 0 { badge_w + 6.0 } else { 0.0 };
        let check_reserve = if selected { 20.0 } else { 0.0 };
        let label_w = (row_ui.available_width() - check_reserve - badge_reserve).max(40.0);
        row_ui.allocate_ui_with_layout(
            Vec2::new(label_w, 28.0),
            Layout::left_to_right(Align::Center),
            |ui| {
                ui.add(
                    Label::new(theme::regular(
                        text,
                        13.0,
                        if selected {
                            pal.accent_blue
                        } else {
                            pal.text_primary
                        },
                    ))
                    .selectable(false)
                    .truncate(),
                );
            },
        );
        if selected || badge_count > 0 {
            row_ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                ui.spacing_mut().item_spacing.x = 6.0;
                if selected {
                    let (chk_rect, _) = ui.allocate_exact_size(Vec2::splat(16.0), Sense::hover());
                    icons::paint_icon(
                        ui.painter(),
                        chk_rect.center(),
                        13.0,
                        IconKind::Check,
                        pal.accent_blue,
                    );
                }
                if badge_count > 0 {
                    let (badge_rect, _) =
                        ui.allocate_exact_size(Vec2::new(badge_w, 18.0), Sense::hover());
                    avatar::draw_badge_count(
                        ui,
                        Pos2::new(badge_rect.right(), badge_rect.center().y),
                        badge_count,
                        pal.unread_badge_bg,
                    );
                }
            });
        }
    }
    resp.on_hover_cursor(CursorIcon::PointingHand)
}

fn filter_tab(
    ui: &mut egui::Ui,
    pal: &ZaloPalette,
    label: &str,
    selected: bool,
    font_size: f32,
) -> egui::Response {
    let font_id = if selected {
        FontId::new(font_size, FontFamily::Name(FONT_SEMIBOLD.into()))
    } else {
        FontId::new(font_size, FontFamily::Proportional)
    };
    let galley = ui
        .painter()
        .layout_no_wrap(label.to_string(), font_id, pal.text_secondary);
    let pad = ui.spacing().button_padding;
    let size = Vec2::new(
        (galley.size().x + pad.x * 2.0).max(24.0),
        (galley.size().y + pad.y * 2.0).max(24.0),
    );
    let (rect, resp) = ui.allocate_exact_size(size, Sense::click());
    if ui.is_rect_visible(rect) {
        let hov = motion::hover_t(ui.ctx(), resp.id, resp.hovered());
        let prs = motion::press_t(ui.ctx(), resp.id, resp.is_pointer_button_down_on());
        let act = motion::bool_t(
            ui.ctx(),
            resp.id.with("act"),
            selected,
            motion::DUR_TAB_SLIDE,
            motion::ease_out_cubic,
        );
        let idle_or_hover = motion::lerp_color(pal.text_secondary, pal.text_primary, hov);
        let text_color = motion::lerp_color(idle_or_hover, pal.accent_blue, act);

        let bg_rect = rect.shrink2(Vec2::new(1.0, 1.0));
        if hov > 0.005 && !selected {
            ui.painter().rect_filled(
                bg_rect,
                CornerRadius::same(6),
                pal.hover_bg.gamma_multiply(hov * 0.75),
            );
        }
        if prs > 0.005 {
            let press_rect = motion::scale_rect_center(bg_rect, 1.0 - prs * 0.03);
            ui.painter().rect_filled(
                press_rect,
                CornerRadius::same(6),
                pal.selected_bg.gamma_multiply(prs * 0.55),
            );
        }
        motion::paint_click_ripple(ui, &resp, bg_rect, 6.0, pal.accent_blue);

        let text_pos = Pos2::new(
            rect.center().x - galley.size().x * 0.5,
            rect.center().y - galley.size().y * 0.5,
        );
        ui.painter()
            .galley_with_override_text_color(text_pos, galley, text_color);
        if resp.has_focus() {
            ui.painter().rect_stroke(
                rect.expand(1.0),
                CornerRadius::same(7),
                Stroke::new(2.0, ui.visuals().selection.bg_fill),
                StrokeKind::Outside,
            );
        }
    }
    resp.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Button, true, label));
    resp.on_hover_cursor(CursorIcon::PointingHand)
}

fn is_raw_bubble_placeholder(s: &str) -> bool {
    let t = s.trim();
    t.is_empty()
        || t.eq_ignore_ascii_case("sendbubblemessage")
        || t.eq_ignore_ascii_case("[attachment]")
        || (t.starts_with("[{") && t.ends_with("}]"))
}

fn format_search_message_preview(msg: &DbMessage, lang: &str) -> String {
    if msg.is_recalled {
        return tr(lang, "Tin nhắn đã được thu hồi").to_string();
    }
    let cleaned: String = msg
        .content_text
        .trim()
        .chars()
        .map(|c| if c == '\n' || c == '\r' { ' ' } else { c })
        .collect();
    if !is_raw_bubble_placeholder(&cleaned) {
        return cleaned;
    }

    let att = parse_message_attachment(msg);
    let title = att.title.trim();
    let title = if is_raw_bubble_placeholder(title) {
        ""
    } else {
        title
    };
    let desc = att.description.trim();
    let desc = if is_raw_bubble_placeholder(desc) {
        ""
    } else {
        desc
    };
    let url = att.url.trim();
    let url = if is_raw_bubble_placeholder(url) {
        ""
    } else {
        url
    };

    match att.kind {
        AttachmentRenderKind::Image => tr(lang, "[Hình ảnh]").to_string(),
        AttachmentRenderKind::Gif => "[GIF]".to_string(),
        AttachmentRenderKind::Video => "[Video]".to_string(),
        AttachmentRenderKind::Voice => tr(lang, "[Tin nhắn thoại]").to_string(),
        AttachmentRenderKind::Sticker => tr(lang, "[Nhãn dán]").to_string(),
        AttachmentRenderKind::File => {
            if !title.is_empty() {
                format!("{} {title}", tr(lang, "[Tệp]"))
            } else {
                tr(lang, "[Tệp đính kèm]").to_string()
            }
        }
        AttachmentRenderKind::Link => {
            if !title.is_empty() {
                format!("{} {title}", tr(lang, "[Liên kết]"))
            } else if !url.is_empty() {
                format!("{} {url}", tr(lang, "[Liên kết]"))
            } else {
                tr(lang, "[Liên kết]").to_string()
            }
        }
        AttachmentRenderKind::Location => {
            let addr = att.address.trim();
            let addr = if is_raw_bubble_placeholder(addr) {
                ""
            } else {
                addr
            };
            if !addr.is_empty() {
                format!("{} {addr}", tr(lang, "[Vị trí]"))
            } else {
                tr(lang, "[Vị trí]").to_string()
            }
        }
        AttachmentRenderKind::Poll => {
            if !title.is_empty() {
                format!("{} {title}", tr(lang, "[Bình chọn]"))
            } else {
                tr(lang, "[Bình chọn]").to_string()
            }
        }
        AttachmentRenderKind::ContactCard => {
            if !title.is_empty() {
                format!("{} {title}", tr(lang, "[Danh thiếp]"))
            } else {
                tr(lang, "[Danh thiếp]").to_string()
            }
        }
        AttachmentRenderKind::Ecard => {
            if !title.is_empty() {
                format!("{} {title}", tr(lang, "[Thiệp]"))
            } else {
                tr(lang, "[Thiệp]").to_string()
            }
        }
        AttachmentRenderKind::GroupInviteCard => {
            if !title.is_empty() {
                format!("{} {title}", tr(lang, "[Nhóm]"))
            } else {
                tr(lang, "[Giới thiệu nhóm]").to_string()
            }
        }
        AttachmentRenderKind::TodoCard => {
            if !title.is_empty() {
                format!("{} {title}", tr(lang, "[Giao việc]"))
            } else {
                tr(lang, "[Công việc]").to_string()
            }
        }
        AttachmentRenderKind::ReminderCard => {
            if !title.is_empty() {
                format!("{} {title}", tr(lang, "[Nhắc hẹn]"))
            } else {
                tr(lang, "[Nhắc hẹn]").to_string()
            }
        }
        AttachmentRenderKind::StickerPackCard => {
            if !title.is_empty() {
                format!("{} {title}", tr(lang, "[Bộ nhãn dán]"))
            } else {
                tr(lang, "[Bộ nhãn dán]").to_string()
            }
        }
        AttachmentRenderKind::CallLog => {
            if !title.is_empty() {
                tr(lang, title).to_string()
            } else {
                tr(lang, "[Cuộc gọi]").to_string()
            }
        }
        AttachmentRenderKind::GroupEvent => {
            if !title.is_empty() {
                title.to_string()
            } else {
                tr(lang, "[Thông báo nhóm]").to_string()
            }
        }
        AttachmentRenderKind::BankCard => {
            if !title.is_empty() {
                format!("{} {title}", tr(lang, "[Thẻ ngân hàng]"))
            } else {
                tr(lang, "[Thẻ ngân hàng]").to_string()
            }
        }
        AttachmentRenderKind::CatalogProduct => {
            if !title.is_empty() {
                format!("{} {title}", tr(lang, "[Sản phẩm]"))
            } else {
                tr(lang, "[Sản phẩm]").to_string()
            }
        }
        AttachmentRenderKind::MiniApp => {
            if !title.is_empty() {
                format!("{} {title}", tr(lang, "[Mini App]"))
            } else {
                "[Mini App]".to_string()
            }
        }
        AttachmentRenderKind::OaZinstant => {
            if !title.is_empty() {
                title.to_string()
            } else if !desc.is_empty() {
                desc.to_string()
            } else {
                tr(lang, "[Thẻ tương tác]").to_string()
            }
        }
        AttachmentRenderKind::Deleted => tr(lang, "[Tin nhắn đã bị xóa]").to_string(),
        AttachmentRenderKind::Text | AttachmentRenderKind::SystemOrOther => {
            if !title.is_empty() {
                title.to_string()
            } else if !desc.is_empty() {
                desc.to_string()
            } else if !url.is_empty() {
                url.to_string()
            } else {
                tr(lang, "[Tin nhắn]").to_string()
            }
        }
    }
}

fn normalize_phone_digits(raw: &str) -> String {
    let digits: String = raw.chars().filter(|c| c.is_ascii_digit()).collect();
    if let Some(rest) = digits.strip_prefix("84")
        && rest.len() >= 8
    {
        format!("0{rest}")
    } else {
        digits
    }
}

fn classify_remote_user_query(raw_query: &str) -> Option<RemoteLookupKind> {
    let clean = raw_query.trim();
    if clean.starts_with('@')
        && clean.chars().count() > 2
        && !clean.contains(char::is_whitespace)
    {
        return Some(RemoteLookupKind::Username);
    }
    let digits = clean.chars().filter(|c| c.is_ascii_digit()).count();
    let valid_phone_chars = !clean.is_empty()
        && clean
            .chars()
            .all(|c| c.is_ascii_digit() || matches!(c, '+' | ' ' | '-' | '(' | ')'));
    if valid_phone_chars && (8..=15).contains(&digits) {
        return Some(RemoteLookupKind::Phone {
            auto_queried: (9..=15).contains(&digits),
        });
    }
    None
}

fn normalize_open_url(raw: &str) -> Option<String> {
    crate::ui::normalize_open_url(raw)
}

fn find_user_display_name(user: &FindUserResult) -> String {
    if !user.display_name.trim().is_empty() {
        user.display_name.clone()
    } else if !user.zalo_name.trim().is_empty() {
        user.zalo_name.clone()
    } else {
        user.uid.clone()
    }
}

fn ensure_cached_user_from_find_result(state: &mut AppState, user: &FindUserResult) {
    if user.uid.trim().is_empty() || state.users.contains_key(&user.uid) {
        return;
    }
    state.users.insert(
        user.uid.clone(),
        DbUser {
            uid: user.uid.clone(),
            display_name: user.display_name.clone(),
            zalo_name: user.zalo_name.clone(),
            username: user.username.clone(),
            avatar: user.avatar.clone(),
            status: user.status.clone(),
            gender: user.gender,
            dob: user.dob,
            cover: user.cover.clone(),
            sdob: user.sdob.clone(),
            biz_pkg_json: user
                .biz_pkg
                .as_ref()
                .and_then(|v| serde_json::to_string(v).ok())
                .unwrap_or_default(),
            ..Default::default()
        },
    );
}

fn draw_search_category_pills(
    ui: &mut egui::Ui,
    pal: &ZaloPalette,
    lang: &str,
    selected: &mut SearchCategoryFilter,
    selected_idx: &mut Option<usize>,
) {
    Frame::new()
        .inner_margin(Margin::symmetric(12, 6))
        .show(ui, |ui| {
            ui.horizontal_wrapped(|ui| {
                ui.spacing_mut().item_spacing = Vec2::splat(6.0);
                for (cat, label) in [
                    (SearchCategoryFilter::All, tr(lang, "Tất cả")),
                    (SearchCategoryFilter::Messages, tr(lang, "Tin nhắn")),
                    (SearchCategoryFilter::Files, tr(lang, "Tệp")),
                    (SearchCategoryFilter::Links, tr(lang, "Liên kết")),
                ] {
                    let active = *selected == cat;
                    let fill = if active {
                        pal.selected_bg
                    } else {
                        pal.input_bg
                    };
                    let fg = if active {
                        pal.accent_blue
                    } else {
                        pal.text_secondary
                    };
                    let stroke = if active {
                        Stroke::new(1.0, pal.accent_blue)
                    } else {
                        Stroke::new(1.0, pal.border)
                    };
                    let text = if active {
                        theme::semibold(label, 12.0, fg)
                    } else {
                        theme::regular(label, 12.0, fg)
                    };
                    if ui
                        .add(
                            egui::Button::new(text)
                                .fill(fill)
                                .stroke(stroke)
                                .corner_radius(CornerRadius::same(12))
                                .min_size(Vec2::new(0.0, 24.0)),
                        )
                        .on_hover_cursor(CursorIcon::PointingHand)
                        .clicked()
                        && *selected != cat
                    {
                        *selected = cat;
                        *selected_idx = None;
                    }
                }
            });
        });
}

fn draw_search_advanced_filter_pills(
    ui: &mut egui::Ui,
    state: &mut AppState,
    runtime: &RuntimeHandle,
    pal: &ZaloPalette,
    raw_query: &str,
    selected_idx: &mut Option<usize>,
) {
    let lang = state.settings.ui_language.clone();
    let mut changed = false;
    let custom_id = search_custom_date_id();
    let mut custom_range = ui
        .ctx()
        .data(|d| d.get_temp::<SearchCustomDateRange>(custom_id).unwrap_or_default());

    Frame::new()
        .inner_margin(Margin::symmetric(12, 2))
        .show(ui, |ui| {
            ui.horizontal_wrapped(|ui| {
                ui.spacing_mut().item_spacing = Vec2::splat(4.0);
                for (df, label) in [
                    (SearchDateFilter::All, tr(&lang, "Tất cả")),
                    (SearchDateFilter::Days7, tr(&lang, "7 ngày")),
                    (SearchDateFilter::Days30, tr(&lang, "30 ngày")),
                ] {
                    let active = !custom_range.enabled && state.search_date_filter == df;
                    let fill = if active { pal.selected_bg } else { pal.input_bg };
                    let fg = if active {
                        pal.accent_blue
                    } else {
                        pal.text_secondary
                    };
                    let stroke = Stroke::new(1.0, if active { pal.accent_blue } else { pal.border });
                    let text = if active {
                        theme::semibold(label, 11.0, fg)
                    } else {
                        theme::regular(label, 11.0, fg)
                    };
                    if ui
                        .add(
                            egui::Button::new(text)
                                .fill(fill)
                                .stroke(stroke)
                                .corner_radius(CornerRadius::same(10))
                                .min_size(Vec2::new(0.0, 22.0)),
                        )
                        .on_hover_cursor(CursorIcon::PointingHand)
                        .clicked()
                        && (custom_range.enabled || state.search_date_filter != df)
                    {
                        custom_range.enabled = false;
                        custom_range.from_ms = None;
                        custom_range.to_ms = None;
                        custom_range.error = None;
                        state.search_date_filter = df;
                        changed = true;
                    }
                }

                let custom_active = custom_range.enabled;
                let custom_fill = if custom_active {
                    pal.selected_bg
                } else {
                    pal.input_bg
                };
                let custom_fg = if custom_active {
                    pal.accent_blue
                } else {
                    pal.text_secondary
                };
                let custom_stroke = Stroke::new(
                    1.0,
                    if custom_active {
                        pal.accent_blue
                    } else {
                        pal.border
                    },
                );
                let custom_text = if custom_active {
                    theme::semibold(tr(&lang, "Tùy chọn"), 11.0, custom_fg)
                } else {
                    theme::regular(tr(&lang, "Tùy chọn"), 11.0, custom_fg)
                };
                if ui
                    .add(
                        egui::Button::new(custom_text)
                            .fill(custom_fill)
                            .stroke(custom_stroke)
                            .corner_radius(CornerRadius::same(10))
                            .min_size(Vec2::new(0.0, 22.0)),
                    )
                    .on_hover_cursor(CursorIcon::PointingHand)
                    .clicked()
                {
                    custom_range.enabled = !custom_range.enabled;
                    if !custom_range.enabled {
                        custom_range.from_ms = None;
                        custom_range.to_ms = None;
                        custom_range.error = None;
                        changed = true;
                    }
                }
            });

            if custom_range.enabled {
                ui.add_space(4.0);
                ui.horizontal_wrapped(|ui| {
                    ui.spacing_mut().item_spacing = Vec2::splat(4.0);
                    ui.label(
                        RichText::new(tr(&lang, "Từ:"))
                            .size(theme::scaled_size(11.0))
                            .color(pal.text_muted),
                    );
                    ui.add_sized(
                        Vec2::new(82.0, 22.0),
                        egui::TextEdit::singleline(&mut custom_range.from_input)
                            .hint_text("DD/MM/YYYY"),
                    );
                    ui.label(
                        RichText::new(tr(&lang, "Đến:"))
                            .size(theme::scaled_size(11.0))
                            .color(pal.text_muted),
                    );
                    ui.add_sized(
                        Vec2::new(82.0, 22.0),
                        egui::TextEdit::singleline(&mut custom_range.to_input)
                            .hint_text("DD/MM/YYYY"),
                    );
                    if ui
                        .add(
                            egui::Button::new(theme::semibold(
                                tr(&lang, "Áp dụng"),
                                11.0,
                                Color32::WHITE,
                            ))
                            .fill(pal.primary_btn_bg)
                            .corner_radius(CornerRadius::same(6))
                            .min_size(Vec2::new(0.0, 22.0)),
                        )
                        .on_hover_cursor(CursorIcon::PointingHand)
                        .clicked()
                    {
                        match (
                            parse_dmy_date_ms(&lang, &custom_range.from_input, false),
                            parse_dmy_date_ms(&lang, &custom_range.to_input, true),
                        ) {
                            (Ok(from_ms), Ok(to_ms)) => {
                                if let (Some(f), Some(t)) = (from_ms, to_ms)
                                    && f > t
                                {
                                    custom_range.error = Some(
                                        tr(&lang, "Ngày bắt đầu phải <= ngày kết thúc").to_string(),
                                    );
                                } else {
                                    custom_range.from_ms = from_ms;
                                    custom_range.to_ms = to_ms;
                                    custom_range.error = None;
                                    state.search_date_filter = SearchDateFilter::All;
                                    changed = true;
                                }
                            }
                            (Err(e), _) | (_, Err(e)) => {
                                custom_range.error = Some(tr(&lang, e.as_str()).to_string());
                            }
                        }
                    }
                });
                if let Some(ref err) = custom_range.error {
                    ui.label(
                        RichText::new(err)
                            .size(theme::scaled_size(10.5))
                            .color(pal.danger_red),
                    );
                }
            }

            ui.add_space(4.0);
            ui.horizontal_wrapped(|ui| {
                ui.spacing_mut().item_spacing = Vec2::splat(4.0);
                for (tf, label) in [
                    (SearchTypeFilter::All, tr(&lang, "Tất cả")),
                    (SearchTypeFilter::Text, tr(&lang, "Văn bản")),
                    (SearchTypeFilter::Image, tr(&lang, "Ảnh")),
                    (SearchTypeFilter::Video, tr(&lang, "Video")),
                    (SearchTypeFilter::File, tr(&lang, "Tệp")),
                    (SearchTypeFilter::Link, tr(&lang, "Liên kết")),
                    (SearchTypeFilter::Voice, tr(&lang, "Thoại")),
                ] {
                    let active = state.search_type_filter == tf;
                    let fill = if active { pal.selected_bg } else { pal.input_bg };
                    let fg = if active {
                        pal.accent_blue
                    } else {
                        pal.text_secondary
                    };
                    let stroke = Stroke::new(1.0, if active { pal.accent_blue } else { pal.border });
                    let text = if active {
                        theme::semibold(label, 11.0, fg)
                    } else {
                        theme::regular(label, 11.0, fg)
                    };
                    if ui
                        .add(
                            egui::Button::new(text)
                                .fill(fill)
                                .stroke(stroke)
                                .corner_radius(CornerRadius::same(10))
                                .min_size(Vec2::new(0.0, 22.0)),
                        )
                        .on_hover_cursor(CursorIcon::PointingHand)
                        .clicked()
                        && state.search_type_filter != tf
                    {
                        state.search_type_filter = tf;
                        changed = true;
                    }
                }
            });
        });

    ui.ctx().data_mut(|d| d.insert_temp(custom_id, custom_range));

    if changed {
        *selected_idx = None;
        let (from_ts, to_ts) = active_custom_search_ts(ui.ctx());
        runtime.send(UiCommand::SearchMessagesAdvanced {
            query: raw_query.to_string(),
            thread: None,
            sender_uid: None,
            date_filter: state.search_date_filter,
            type_filter: state.search_type_filter,
            from_ts,
            to_ts,
        });
    }
}

#[allow(clippy::too_many_arguments)]
fn draw_remote_user_lookup_section(
    ui: &mut egui::Ui,
    state: &mut AppState,
    runtime: &RuntimeHandle,
    pal: &ZaloPalette,
    raw_query: &str,
    remote_kind: Option<RemoteLookupKind>,
    cached_phone_hit: bool,
    matched_phone_result: Option<&Option<FindUserResult>>,
    conv_user_ids: &HashSet<String>,
    friend_hit_ids: &HashSet<String>,
) -> bool {
    let found_user = matched_phone_result
        .and_then(|res| res.as_ref())
        .filter(|u| !conv_user_ids.contains(&u.uid) && !friend_hit_ids.contains(&u.uid))
        .cloned();
    let show_not_found = matched_phone_result.is_some_and(Option::is_none)
        && remote_kind.is_some()
        && !cached_phone_hit;
    let show_lookup_btn = found_user.is_none()
        && !show_not_found
        && remote_kind.is_some()
        && !cached_phone_hit;

    if found_user.is_none() && !show_not_found && !show_lookup_btn {
        return false;
    }

    let lang = state.settings.ui_language.clone();
    draw_search_section_header(ui, pal, tr(&lang, "Tìm trên Zalo"));
    ui.add_space(4.0);

    let mut clear_after = false;
    if let Some(user) = found_user {
        let name = find_user_display_name(&user);
        let is_self = !state.self_uid.is_empty() && user.uid == state.self_uid;
        let is_friend = state.users.get(&user.uid).is_some_and(|u| u.is_friend);
        let already_sent = state.sent_requests.iter().any(|r| r.user_id == user.uid);
        let subtitle = if !user.status.trim().is_empty() {
            user.status.clone()
        } else if is_self {
            tr(&lang, "Chính bạn").to_string()
        } else if is_friend {
            tr(&lang, "Bạn bè").to_string()
        } else if already_sent {
            tr(&lang, "Đã gửi lời mời kết bạn").to_string()
        } else {
            raw_query.to_string()
        };

        Frame::new()
            .fill(pal.card_bg)
            .corner_radius(CornerRadius::same(10))
            .stroke(Stroke::new(1.0, pal.border))
            .inner_margin(Margin::same(10))
            .outer_margin(Margin::symmetric(10, 0))
            .show(ui, |ui| {
                ui.set_width((ui.available_width()).max(80.0));
                let header_resp = ui
                    .horizontal(|ui| {
                        let av_resp = avatar::draw_avatar_on(
                            ui,
                            state,
                            runtime,
                            pal,
                            &user.avatar,
                            &name,
                            42.0,
                            is_user_online_at(state, &user.uid, Utc::now().timestamp_millis()),
                            false,
                            pal.card_bg,
                        );
                        ui.add_space(4.0);
                        ui.vertical(|ui| {
                            ui.set_width(ui.available_width());
                            ui.spacing_mut().item_spacing.y = 2.0;
                            ui.add(
                                Label::new(theme::semibold(&name, 13.5, pal.text_primary))
                                    .selectable(false)
                                    .truncate(),
                            );
                            ui.add(
                                Label::new(theme::regular(&subtitle, 12.0, pal.text_secondary))
                                    .selectable(false)
                                    .truncate(),
                            );
                        });
                        av_resp
                    })
                    .response
                    .interact(Sense::click())
                    .on_hover_cursor(CursorIcon::PointingHand);

                if header_resp.clicked() {
                    save_recent_search(runtime, raw_query);
                    ensure_cached_user_from_find_result(state, &user);
                    if is_self {
                        state.modal = ModalKind::ProfileAndLogout;
                    } else {
                        select_thread(state, runtime, ThreadKey::user(&user.uid));
                    }
                    clear_after = true;
                }

                ui.add_space(8.0);
                ui.horizontal_wrapped(|ui| {
                    ui.spacing_mut().item_spacing = Vec2::splat(6.0);
                    if !is_self
                        && ui
                            .add(
                                egui::Button::new(theme::semibold(
                                    tr(&lang, "Nhắn tin"),
                                    12.0,
                                    Color32::WHITE,
                                ))
                                .fill(pal.primary_btn_bg)
                                .corner_radius(CornerRadius::same(6)),
                            )
                            .on_hover_cursor(CursorIcon::PointingHand)
                            .clicked()
                    {
                        save_recent_search(runtime, raw_query);
                        ensure_cached_user_from_find_result(state, &user);
                        select_thread(state, runtime, ThreadKey::user(&user.uid));
                        clear_after = true;
                    }
                    if !is_self
                        && !is_friend
                        && !already_sent
                        && ui
                            .add(
                                egui::Button::new(theme::semibold(
                                    tr(&lang, "Kết bạn"),
                                    12.0,
                                    pal.accent_blue,
                                ))
                                .fill(pal.selected_bg)
                                .stroke(Stroke::new(1.0, pal.border))
                                .corner_radius(CornerRadius::same(6)),
                            )
                            .on_hover_cursor(CursorIcon::PointingHand)
                            .clicked()
                    {
                        save_recent_search(runtime, raw_query);
                        ensure_cached_user_from_find_result(state, &user);
                        state.modal = ModalKind::AddFriend {
                            phone: raw_query.to_string(),
                            searching: false,
                            result: Some(user.clone()),
                            greeting: tr(&lang, "Xin chào, kết bạn với mình nhé!").to_string(),
                            error: None,
                        };
                        clear_after = true;
                    }
                    if ui
                        .add(
                            egui::Button::new(theme::regular(
                                tr(&lang, "Xem hồ sơ"),
                                12.0,
                                pal.text_primary,
                            ))
                            .fill(pal.input_bg)
                            .stroke(Stroke::new(1.0, pal.border))
                            .corner_radius(CornerRadius::same(6)),
                        )
                        .on_hover_cursor(CursorIcon::PointingHand)
                        .clicked()
                    {
                        save_recent_search(runtime, raw_query);
                        ensure_cached_user_from_find_result(state, &user);
                        state.modal = if is_self {
                            ModalKind::ProfileAndLogout
                        } else {
                            ModalKind::UserProfile(user.uid.clone())
                        };
                        clear_after = true;
                    }
                });
            });
    } else if show_not_found {
        Frame::new()
            .fill(pal.input_bg)
            .corner_radius(CornerRadius::same(8))
            .inner_margin(Margin::symmetric(12, 8))
            .outer_margin(Margin::symmetric(10, 0))
            .show(ui, |ui| {
                ui.set_width(ui.available_width());
                ui.horizontal_wrapped(|ui| {
                    ui.label(theme::regular(
                        format!(
                            "{} \"{raw_query}\"",
                            tr(&lang, "Không tìm thấy tài khoản Zalo cho")
                        ),
                        12.5,
                        pal.text_muted,
                    ));
                    if let Some(kind) = remote_kind
                        && ui
                            .add(
                                egui::Button::new(theme::semibold(
                                    tr(&lang, "Tìm lại"),
                                    12.0,
                                    pal.accent_blue,
                                ))
                                .fill(Color32::TRANSPARENT)
                                .stroke(Stroke::NONE),
                            )
                            .on_hover_cursor(CursorIcon::PointingHand)
                            .clicked()
                    {
                        trigger_remote_user_lookup(state, runtime, raw_query, kind);
                    }
                });
            });
    } else if let Some(kind) = remote_kind {
        Frame::new()
            .fill(pal.selected_bg)
            .corner_radius(CornerRadius::same(8))
            .inner_margin(Margin::symmetric(10, 8))
            .outer_margin(Margin::symmetric(10, 0))
            .show(ui, |ui| {
                ui.set_width(ui.available_width());
                if ui
                    .add(
                        egui::Button::new(theme::semibold(
                            format!("{}: {raw_query}", tr(&lang, "Tìm trên Zalo")),
                            12.5,
                            pal.accent_blue,
                        ))
                        .fill(Color32::TRANSPARENT)
                        .stroke(Stroke::NONE),
                    )
                    .on_hover_cursor(CursorIcon::PointingHand)
                    .clicked()
                {
                    save_recent_search(runtime, raw_query);
                    trigger_remote_user_lookup(state, runtime, raw_query, kind);
                }
            });
    }

    if clear_after {
        clear_global_search(state);
    }
    clear_after
}

fn trigger_remote_user_lookup(
    state: &mut AppState,
    runtime: &RuntimeHandle,
    raw_query: &str,
    kind: RemoteLookupKind,
) {
    match kind {
        RemoteLookupKind::Phone {
            auto_queried: false,
        } => {
            state.modal = ModalKind::AddFriend {
                phone: raw_query.to_string(),
                searching: true,
                result: None,
                greeting: tr(&state.settings.ui_language, "Xin chào, kết bạn với mình nhé!")
                    .to_string(),
                error: None,
            };
            runtime.send(UiCommand::FindUserByPhone(raw_query.to_string()));
        }
        RemoteLookupKind::Phone { auto_queried: true } | RemoteLookupKind::Username => {
            state.global_search_phone_result = None;
            runtime.send(UiCommand::GlobalSearchMessages(raw_query.to_string()));
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn draw_global_search_results(
    ui: &mut egui::Ui,
    state: &mut AppState,
    runtime: &RuntimeHandle,
    pal: &ZaloPalette,
    raw_query: &str,
    hidden_unlocked: bool,
    search_nav_active: bool,
    enter_submitted: bool,
) {
    let now_ms = Utc::now().timestamp_millis();
    let folded_query = fold_vietnamese(raw_query);
    let needle = if folded_query.is_empty() {
        raw_query.to_lowercase()
    } else {
        folded_query
    };

    let is_four_digit_pin =
        raw_query.len() == 4 && raw_query.chars().all(|c| c.is_ascii_digit());
    let pin_matches_hidden = is_four_digit_pin
        && state
            .hidden_pin_md5
            .as_deref()
            .is_some_and(|expected| md5_hex(raw_query.as_bytes()) == expected);

    let lang = state.settings.ui_language.clone();
    if pin_matches_hidden {
        ui.add_space(6.0);
        Frame::new()
            .fill(pal.selected_bg)
            .corner_radius(CornerRadius::same(8))
            .inner_margin(Margin::symmetric(12, 8))
            .outer_margin(Margin::symmetric(10, 0))
            .show(ui, |ui| {
                ui.horizontal(|ui| {
                    let (ic_r, _) = ui.allocate_exact_size(Vec2::splat(20.0), Sense::hover());
                    icons::paint_icon(
                        ui.painter(),
                        ic_r.center(),
                        15.0,
                        IconKind::Lock,
                        pal.hidden_lock_accent,
                    );
                    ui.label(theme::semibold(
                        tr(&lang, "Mở danh sách trò chuyện ẩn"),
                        13.0,
                        pal.text_primary,
                    ));
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        if ui
                            .add(
                                egui::Button::new(
                                    theme::semibold(tr(&lang, "Xem"), 12.0, Color32::WHITE),
                                )
                                .fill(pal.primary_btn_bg)
                                .corner_radius(CornerRadius::same(6)),
                            )
                            .on_hover_cursor(CursorIcon::PointingHand)
                            .clicked()
                        {
                            if !hidden_unlocked {
                                runtime.send(UiCommand::UnlockHiddenChats(raw_query.to_string()));
                            }
                            state.conv_filter = ConvFilter::Hidden;
                            clear_global_search(state);
                            ui.ctx()
                                .data_mut(|d| d.remove::<SearchUiState>(search_ui_state_id()));
                        }
                    });
                });
            });
    }

    let search_id = search_ui_state_id();
    let mut ui_state = ui
        .ctx()
        .data_mut(|d| d.get_temp::<SearchUiState>(search_id).unwrap_or_default());
    if ui_state.query != raw_query {
        ui_state = SearchUiState {
            query: raw_query.to_string(),
            category: ui_state.category,
            ..Default::default()
        };
    }

    if !pin_matches_hidden && raw_query.chars().count() >= 2 {
        draw_search_category_pills(
            ui,
            pal,
            &lang,
            &mut ui_state.category,
            &mut ui_state.selected_idx,
        );
        if matches!(
            ui_state.category,
            SearchCategoryFilter::All | SearchCategoryFilter::Messages
        ) {
            draw_search_advanced_filter_pills(
                ui,
                state,
                runtime,
                pal,
                raw_query,
                &mut ui_state.selected_idx,
            );
        }
    } else if ui_state.category != SearchCategoryFilter::All {
        ui_state.category = SearchCategoryFilter::All;
    }

    let hidden_threads: HashSet<(String, i32)> = state
        .conversations
        .iter()
        .filter(|c| c.is_hidden)
        .map(|c| (c.thread_id.clone(), c.thread_type))
        .collect();

    let conv_hits: Vec<usize> = if ui_state.category == SearchCategoryFilter::All {
        state
            .conversations
            .iter()
            .enumerate()
            .filter_map(|(idx, c)| {
                if c.is_hidden && !hidden_unlocked {
                    return None;
                }
                if c.is_cloud {
                    return (fold_vietnamese("Cloud của tôi").contains(&needle)
                        || fold_vietnamese(&c.last_msg_preview).contains(&needle))
                    .then_some(idx);
                }
                if c.thread_type == thread_type::USER {
                    let display_title = state.user_display_label(&c.thread_id, &c.title);
                    if fold_vietnamese(&display_title).contains(&needle)
                        || fold_vietnamese(&c.title).contains(&needle)
                        || fold_vietnamese(&c.last_msg_preview).contains(&needle)
                    {
                        return Some(idx);
                    }
                    if let Some(u) = state.users.get(&c.thread_id)
                        && (fold_vietnamese(&u.alias).contains(&needle)
                            || fold_vietnamese(&u.display_name).contains(&needle)
                            || fold_vietnamese(&u.zalo_name).contains(&needle)
                            || fold_vietnamese(&u.phone).contains(&needle))
                    {
                        return Some(idx);
                    }
                    return None;
                }
                if fold_vietnamese(&c.title).contains(&needle)
                    || fold_vietnamese(&c.last_msg_preview).contains(&needle)
                {
                    return Some(idx);
                }
                if let Some(g) = state.groups.get(&c.thread_id)
                    && (fold_vietnamese(&g.name).contains(&needle)
                        || fold_vietnamese(&g.description).contains(&needle))
                {
                    return Some(idx);
                }
                None
            })
            .collect()
    } else {
        Vec::new()
    };

    let conv_user_ids: HashSet<String> = conv_hits
        .iter()
        .filter_map(|&idx| {
            let c = &state.conversations[idx];
            (c.thread_type == thread_type::USER).then(|| c.thread_id.clone())
        })
        .collect();
    let conv_group_ids: HashSet<String> = conv_hits
        .iter()
        .filter_map(|&idx| {
            let c = &state.conversations[idx];
            (c.thread_type == thread_type::GROUP).then(|| c.thread_id.clone())
        })
        .collect();

    let mut friend_hits: Vec<DbUser> = if ui_state.category == SearchCategoryFilter::All {
        state
            .users
            .values()
            .filter(|u| {
                let is_hidden_dm = hidden_threads.contains(&(u.uid.clone(), thread_type::USER));
                (!is_hidden_dm || hidden_unlocked)
                    && u.is_friend
                    && u.uid != state.self_uid
                    && !conv_user_ids.contains(&u.uid)
                    && (fold_vietnamese(&u.alias).contains(&needle)
                        || fold_vietnamese(&u.display_name).contains(&needle)
                        || fold_vietnamese(&u.zalo_name).contains(&needle)
                        || fold_vietnamese(&u.phone).contains(&needle))
            })
            .cloned()
            .collect()
    } else {
        Vec::new()
    };
    friend_hits
        .sort_by_cached_key(|u| fold_vietnamese(&state.user_display_label(&u.uid, &u.display_name)));
    let friend_hit_ids: HashSet<String> = friend_hits.iter().map(|u| u.uid.clone()).collect();

    let mut group_hits: Vec<DbGroup> = if ui_state.category == SearchCategoryFilter::All {
        state
            .groups
            .values()
            .filter(|g| {
                let is_hidden_grp =
                    hidden_threads.contains(&(g.group_id.clone(), thread_type::GROUP));
                (!is_hidden_grp || hidden_unlocked)
                    && !conv_group_ids.contains(&g.group_id)
                    && (fold_vietnamese(&g.name).contains(&needle)
                        || fold_vietnamese(&g.description).contains(&needle))
            })
            .cloned()
            .collect()
    } else {
        Vec::new()
    };
    group_hits.sort_by_cached_key(|g| fold_vietnamese(&g.name));

    let custom_date = ui
        .ctx()
        .data(|d| d.get_temp::<SearchCustomDateRange>(search_custom_date_id()).unwrap_or_default());
    let custom_ts_ok = |ts: i64| -> bool {
        if !custom_date.enabled {
            return true;
        }
        let ts_ms = normalize_ts_ms(ts);
        if let Some(from) = custom_date.from_ms
            && ts_ms < from
        {
            return false;
        }
        if let Some(to) = custom_date.to_ms
            && ts_ms > to
        {
            return false;
        }
        true
    };

    let msg_hits: Vec<DbMessage> = if raw_query.chars().count() >= 2
        && matches!(
            ui_state.category,
            SearchCategoryFilter::All | SearchCategoryFilter::Messages
        ) {
        state
            .global_search_messages
            .iter()
            .filter(|m| {
                (hidden_unlocked
                    || !hidden_threads.contains(&(m.thread_id.clone(), m.thread_type)))
                    && custom_ts_ok(m.ts)
            })
            .cloned()
            .collect()
    } else {
        Vec::new()
    };

    let file_hits: Vec<DbMediaStoreItem> = if raw_query.chars().count() >= 2
        && matches!(
            ui_state.category,
            SearchCategoryFilter::All | SearchCategoryFilter::Files
        ) {
        state
            .global_search_files
            .iter()
            .filter(|item| {
                (hidden_unlocked
                    || !hidden_threads.contains(&(item.thread_id.clone(), item.thread_type)))
                    && custom_ts_ok(item.ts)
            })
            .cloned()
            .collect()
    } else {
        Vec::new()
    };

    let link_hits: Vec<DbMediaStoreItem> = if raw_query.chars().count() >= 2
        && matches!(
            ui_state.category,
            SearchCategoryFilter::All | SearchCategoryFilter::Links
        ) {
        state
            .global_search_links
            .iter()
            .filter(|item| {
                (hidden_unlocked
                    || !hidden_threads.contains(&(item.thread_id.clone(), item.thread_type)))
                    && custom_ts_ok(item.ts)
            })
            .cloned()
            .collect()
    } else {
        Vec::new()
    };

    let remote_kind = if ui_state.category == SearchCategoryFilter::All && !pin_matches_hidden {
        classify_remote_user_query(raw_query)
    } else {
        None
    };
    let cached_phone_hit = matches!(remote_kind, Some(RemoteLookupKind::Phone { .. })) && {
        let target_norm = normalize_phone_digits(raw_query);
        !target_norm.is_empty()
            && state.users.values().any(|u| {
                !u.phone.is_empty() && normalize_phone_digits(&u.phone) == target_norm
            })
    };
    let matched_phone_result = if ui_state.category == SearchCategoryFilter::All {
        state
            .global_search_phone_result
            .as_ref()
            .filter(|(q, _)| q == raw_query)
            .map(|(_, res)| res.clone())
    } else {
        None
    };

    let has_remote_section = matched_phone_result.as_ref().is_some_and(|opt| {
        opt.as_ref()
            .is_some_and(|u| !conv_user_ids.contains(&u.uid) && !friend_hit_ids.contains(&u.uid))
            || (opt.is_none() && remote_kind.is_some() && !cached_phone_hit)
    }) || (remote_kind.is_some() && !cached_phone_hit);

    if !pin_matches_hidden
        && !has_remote_section
        && conv_hits.is_empty()
        && friend_hits.is_empty()
        && group_hits.is_empty()
        && msg_hits.is_empty()
        && file_hits.is_empty()
        && link_hits.is_empty()
    {
        if enter_submitted {
            save_recent_search(runtime, raw_query);
        }
        let empty_msg = match ui_state.category {
            SearchCategoryFilter::All => tr(&lang, "Không tìm thấy kết quả phù hợp"),
            SearchCategoryFilter::Messages => tr(&lang, "Không tìm thấy tin nhắn phù hợp"),
            SearchCategoryFilter::Files => tr(&lang, "Không tìm thấy tệp phù hợp"),
            SearchCategoryFilter::Links => tr(&lang, "Không tìm thấy liên kết phù hợp"),
        };
        ui_state.selected_idx = None;
        ui.ctx().data_mut(|d| d.insert_temp(search_id, ui_state));
        ui.add_space(28.0);
        ui.vertical_centered(|ui| {
            ui.label(theme::regular(empty_msg, 13.5, pal.text_muted));
        });
        return;
    }

    let friends_limit = if ui_state.friends_expanded {
        friend_hits.len()
    } else {
        friend_hits.len().min(SEARCH_FRIENDS_INITIAL)
    };
    let groups_limit = if ui_state.groups_expanded {
        group_hits.len()
    } else {
        group_hits.len().min(SEARCH_GROUPS_INITIAL)
    };
    let msgs_limit = if ui_state.msgs_expanded {
        msg_hits.len()
    } else {
        msg_hits.len().min(SEARCH_MSGS_INITIAL)
    };
    let files_limit = if ui_state.files_expanded {
        file_hits.len()
    } else {
        file_hits.len().min(SEARCH_FILES_INITIAL)
    };
    let links_limit = if ui_state.links_expanded {
        link_hits.len()
    } else {
        link_hits.len().min(SEARCH_LINKS_INITIAL)
    };
    let total_visible_hits =
        conv_hits.len() + friends_limit + groups_limit + msgs_limit + files_limit + links_limit;

    let (arrow_down, arrow_up, enter_pressed) = if search_nav_active {
        ui.input(|i| {
            (
                i.key_pressed(egui::Key::ArrowDown),
                i.key_pressed(egui::Key::ArrowUp),
                i.key_pressed(egui::Key::Enter),
            )
        })
    } else {
        (false, false, false)
    };

    let mut nav_moved = false;
    if total_visible_hits == 0 {
        ui_state.selected_idx = None;
    } else {
        if let Some(idx) = ui_state.selected_idx
            && idx >= total_visible_hits
        {
            ui_state.selected_idx = Some(total_visible_hits - 1);
        }
        if arrow_down {
            ui_state.selected_idx = Some(match ui_state.selected_idx {
                None => 0,
                Some(idx) => (idx + 1).min(total_visible_hits - 1),
            });
            nav_moved = true;
        } else if arrow_up {
            ui_state.selected_idx = Some(match ui_state.selected_idx {
                None => total_visible_hits - 1,
                Some(0) => 0,
                Some(idx) => idx - 1,
            });
            nav_moved = true;
        }
    }

    if enter_pressed && search_nav_active && pin_matches_hidden && ui_state.selected_idx.is_none() {
        if !hidden_unlocked {
            runtime.send(UiCommand::UnlockHiddenChats(raw_query.to_string()));
        }
        state.conv_filter = ConvFilter::Hidden;
        clear_global_search(state);
        ui.ctx().data_mut(|d| d.remove::<SearchUiState>(search_id));
        return;
    }

    let activate_idx = if enter_pressed && search_nav_active && total_visible_hits > 0 {
        Some(ui_state.selected_idx.unwrap_or(0))
    } else {
        None
    };
    if enter_submitted && !pin_matches_hidden && activate_idx.is_none() {
        save_recent_search(runtime, raw_query);
    }

    let mut hit_cursor = 0usize;
    let mut activated_any = false;

    if has_remote_section
        && draw_remote_user_lookup_section(
            ui,
            state,
            runtime,
            pal,
            raw_query,
            remote_kind,
            cached_phone_hit,
            matched_phone_result.as_ref(),
            &conv_user_ids,
            &friend_hit_ids,
        )
    {
        activated_any = true;
    }

    if !activated_any && !conv_hits.is_empty() {
        draw_search_section_header(
            ui,
            pal,
            &format!("{} ({})", tr(&lang, "Hội thoại"), conv_hits.len()),
        );
        for &conv_idx in &conv_hits {
            let idx = hit_cursor;
            hit_cursor += 1;
            let kbd_focused = ui_state.selected_idx == Some(idx);
            let conv = state.conversations[conv_idx].clone();
            let (row_resp, row_clicked) = ui
                .push_id(("search_conv", &conv.thread_id, conv.thread_type), |ui| {
                    draw_conversation_row_inner(
                        ui,
                        state,
                        runtime,
                        pal,
                        &conv,
                        kbd_focused,
                        Some(raw_query),
                    )
                })
                .inner;
            if nav_moved && kbd_focused {
                row_resp.scroll_to_me(None);
            }
            if row_clicked || activate_idx == Some(idx) {
                if !pin_matches_hidden {
                    save_recent_search(runtime, raw_query);
                }
                if !row_clicked {
                    let key = ThreadKey::from_db(&conv.thread_id, conv.thread_type);
                    select_thread(state, runtime, key);
                }
                clear_global_search(state);
                activated_any = true;
            }
        }
    }

    if !activated_any && !friend_hits.is_empty() {
        draw_search_section_header(
            ui,
            pal,
            &format!("{} ({})", tr(&lang, "Bạn bè"), friend_hits.len()),
        );
        for friend in friend_hits.iter().take(friends_limit) {
            let idx = hit_cursor;
            hit_cursor += 1;
            let kbd_focused = ui_state.selected_idx == Some(idx);
            let name = state.user_display_label(&friend.uid, &friend.display_name);
            let sub = if !friend.phone.is_empty() {
                friend.phone.as_str()
            } else {
                tr(&lang, "Bạn bè")
            };
            let online = is_user_online_at(state, &friend.uid, now_ms);
            let resp = ui
                .push_id(("search_friend", &friend.uid), |ui| {
                    draw_simple_search_row(
                        ui,
                        state,
                        runtime,
                        pal,
                        SimpleSearchRow {
                            avatar_url: &friend.avatar,
                            title: &name,
                            subtitle: sub,
                            time_str: "",
                            highlight_query: raw_query,
                            online,
                            is_cloud: false,
                            collage_tiles: None,
                            collage_total_members: 0,
                            kbd_focused,
                        },
                    )
                })
                .inner;
            if nav_moved && kbd_focused {
                resp.scroll_to_me(None);
            }
            if resp.clicked() || activate_idx == Some(idx) {
                if !pin_matches_hidden {
                    save_recent_search(runtime, raw_query);
                }
                let key = ThreadKey::user(&friend.uid);
                select_thread(state, runtime, key);
                clear_global_search(state);
                activated_any = true;
            }
        }
        if friend_hits.len() > SEARCH_FRIENDS_INITIAL {
            draw_search_expand_toggle(
                ui,
                pal,
                &lang,
                friend_hits.len(),
                SEARCH_FRIENDS_INITIAL,
                &mut ui_state.friends_expanded,
            );
        }
    }

    if !activated_any && !group_hits.is_empty() {
        draw_search_section_header(
            ui,
            pal,
            &format!("{} ({})", tr(&lang, "Nhóm"), group_hits.len()),
        );
        for group in group_hits.iter().take(groups_limit) {
            let idx = hit_cursor;
            hit_cursor += 1;
            let kbd_focused = ui_state.selected_idx == Some(idx);
            let title = if group.name.is_empty() {
                format!("{} {}", tr(&lang, "Nhóm"), group.group_id)
            } else {
                group.name.clone()
            };
            let count = group
                .total_member
                .max(group.member_ids.len() as i32)
                .max(group.members.len() as i32);
            let sub = format!("{count} {}", tr(&lang, "thành viên"));
            let collage_tiles = if group.avatar.trim().is_empty() {
                ensure_group_collage_textures(state, runtime, &group.group_id);
                Some(state.group_member_tiles(&group.group_id))
            } else {
                None
            };
            let resp = ui
                .push_id(("search_group", &group.group_id), |ui| {
                    draw_simple_search_row(
                        ui,
                        state,
                        runtime,
                        pal,
                        SimpleSearchRow {
                            avatar_url: &group.avatar,
                            title: &title,
                            subtitle: &sub,
                            time_str: "",
                            highlight_query: raw_query,
                            online: false,
                            is_cloud: false,
                            collage_tiles: collage_tiles.as_deref(),
                            collage_total_members: count.max(0) as usize,
                            kbd_focused,
                        },
                    )
                })
                .inner;
            if nav_moved && kbd_focused {
                resp.scroll_to_me(None);
            }
            if resp.clicked() || activate_idx == Some(idx) {
                if !pin_matches_hidden {
                    save_recent_search(runtime, raw_query);
                }
                let key = ThreadKey::group(&group.group_id);
                select_thread(state, runtime, key);
                clear_global_search(state);
                activated_any = true;
            }
        }
        if group_hits.len() > SEARCH_GROUPS_INITIAL {
            draw_search_expand_toggle(
                ui,
                pal,
                &lang,
                group_hits.len(),
                SEARCH_GROUPS_INITIAL,
                &mut ui_state.groups_expanded,
            );
        }
    }

    if !activated_any && !msg_hits.is_empty() {
        draw_search_section_header(
            ui,
            pal,
            &format!("{} ({})", tr(&lang, "Tin nhắn"), msg_hits.len()),
        );
        for (msg_i, msg) in msg_hits.iter().take(msgs_limit).enumerate() {
            let idx = hit_cursor;
            hit_cursor += 1;
            let kbd_focused = ui_state.selected_idx == Some(idx);
            let key = ThreadKey::from_db(&msg.thread_id, msg.thread_type);
            if key.thread_type == ThreadType::Group {
                ensure_group_collage_textures(state, runtime, &key.thread_id);
            }
            let resolved = resolve_thread_display(state, &key);
            let (title, avt, is_cloud, collage_tiles) =
                (resolved.title, resolved.avatar, resolved.is_cloud, resolved.collage_tiles);
            let sender = if msg.is_self {
                tr(&lang, "Bạn").to_string()
            } else {
                state.resolve_sender_name(&msg.uid_from, &msg.sender_name)
            };
            let preview_body = format_search_message_preview(msg, &lang);
            let sub = if sender.is_empty() {
                preview_body
            } else {
                format!("{sender}: {preview_body}")
            };
            let time_str = format_short_time(msg.ts);
            let online = key.thread_type == ThreadType::User
                && !is_cloud
                && is_user_online_at(state, &key.thread_id, now_ms);

            let resp = ui
                .push_id(("search_msg", msg_i, &msg.cli_msg_id, &msg.msg_id), |ui| {
                    draw_simple_search_row(
                        ui,
                        state,
                        runtime,
                        pal,
                        SimpleSearchRow {
                            avatar_url: &avt,
                            title: &title,
                            subtitle: &sub,
                            time_str: &time_str,
                            highlight_query: raw_query,
                            online,
                            is_cloud,
                            collage_tiles: collage_tiles.as_deref(),
                            collage_total_members: if key.thread_type == ThreadType::Group {
                                state
                                    .groups
                                    .get(&key.thread_id)
                                    .map(|g| g.total_member.max(0) as usize)
                                    .unwrap_or(0)
                            } else {
                                0
                            },
                            kbd_focused,
                        },
                    )
                })
                .inner;
            if nav_moved && kbd_focused {
                resp.scroll_to_me(None);
            }
            if resp.clicked() || activate_idx == Some(idx) {
                if !pin_matches_hidden {
                    save_recent_search(runtime, raw_query);
                }
                let msg_id_opt = (!msg.msg_id.is_empty()).then_some(msg.msg_id.as_str());
                let cli_msg_id = msg.cli_msg_id.trim().parse::<i64>().ok();
                state.clear_transient_chat_state();
                right_drawer::jump_to_thread_message(
                    state,
                    runtime,
                    &key,
                    msg_id_opt,
                    cli_msg_id,
                );
                if is_cloud {
                    state.nav_tab = NavTab::Messages;
                }
                clear_global_search(state);
                activated_any = true;
            }
        }
        if msg_hits.len() > SEARCH_MSGS_INITIAL {
            draw_search_expand_toggle(
                ui,
                pal,
                &lang,
                msg_hits.len(),
                SEARCH_MSGS_INITIAL,
                &mut ui_state.msgs_expanded,
            );
        }
    }

    if !activated_any && !file_hits.is_empty() {
        draw_search_section_header(
            ui,
            pal,
            &format!("{} ({})", tr(&lang, "Tệp"), file_hits.len()),
        );
        for (file_i, item) in file_hits.iter().take(files_limit).enumerate() {
            let idx = hit_cursor;
            hit_cursor += 1;
            let kbd_focused = ui_state.selected_idx == Some(idx);
            let key = ThreadKey::from_db(&item.thread_id, item.thread_type);
            let thread_title = resolve_thread_display(state, &key).title;
            let file_name = if !item.title.trim().is_empty() {
                item.title.trim().to_string()
            } else {
                right_drawer::filename_from_url(&item.url)
                    .unwrap_or_else(|| tr(&lang, "Tệp đính kèm").to_string())
            };
            let ext = right_drawer::infer_file_ext(&file_name, &item.url, "");
            let ext_badge = if !ext.is_empty() && ext.len() <= 4 {
                Some(ext.to_ascii_uppercase())
            } else {
                None
            };
            let subtitle = if item.file_size > 0 {
                format!(
                    "{} • {thread_title}",
                    format_file_size(item.file_size as u64)
                )
            } else if !ext.is_empty() {
                format!("{} • {thread_title}", ext.to_ascii_uppercase())
            } else {
                thread_title
            };
            let time_str = format_short_time(item.ts);

            let resp = ui
                .push_id(("search_file", file_i, &item.item_id, &item.thread_id), |ui| {
                    draw_media_search_row(
                        ui,
                        pal,
                        IconKind::FileDoc,
                        ext_badge.as_deref(),
                        &file_name,
                        &subtitle,
                        &time_str,
                        raw_query,
                        kbd_focused,
                    )
                })
                .inner;
            if nav_moved && kbd_focused {
                resp.scroll_to_me(None);
            }
            if resp.clicked() || activate_idx == Some(idx) {
                if !pin_matches_hidden {
                    save_recent_search(runtime, raw_query);
                }
                if !item.url.trim().is_empty() {
                    runtime.send(UiCommand::DownloadAndOpenFile {
                        url: item.url.clone(),
                        filename: file_name.clone(),
                    });
                } else {
                    select_thread(state, runtime, key.clone());
                    clear_global_search(state);
                    activated_any = true;
                }
            }
            resp.context_menu(|ui| {
                if !item.url.trim().is_empty() {
                    if ui.button(tr(&lang, "Mở tệp")).clicked() {
                        save_recent_search(runtime, raw_query);
                        runtime.send(UiCommand::DownloadAndOpenFile {
                            url: item.url.clone(),
                            filename: file_name.clone(),
                        });
                        ui.close();
                    }
                    if ui.button(tr(&lang, "Lưu về máy...")).clicked() {
                        save_recent_search(runtime, raw_query);
                        runtime.send(UiCommand::PickAndSaveMedia {
                            url: item.url.clone(),
                            default_filename: file_name.clone(),
                        });
                        ui.close();
                    }
                    if ui.button(tr(&lang, "Sao chép liên kết")).clicked() {
                        right_drawer::copy_text_to_clipboard(
                            state,
                            &item.url,
                            tr(&lang, "Đã sao chép liên kết tệp."),
                            tr(&lang, "Không sao chép được liên kết"),
                        );
                        ui.close();
                    }
                }
                if ui.button(tr(&lang, "Đi tới hội thoại")).clicked() {
                    save_recent_search(runtime, raw_query);
                    select_thread(state, runtime, key.clone());
                    clear_global_search(state);
                    ui.close();
                }
            });
        }
        if file_hits.len() > SEARCH_FILES_INITIAL {
            draw_search_expand_toggle(
                ui,
                pal,
                &lang,
                file_hits.len(),
                SEARCH_FILES_INITIAL,
                &mut ui_state.files_expanded,
            );
        }
    }

    if !activated_any && !link_hits.is_empty() {
        draw_search_section_header(
            ui,
            pal,
            &format!("{} ({})", tr(&lang, "Liên kết"), link_hits.len()),
        );
        for (link_i, item) in link_hits.iter().take(links_limit).enumerate() {
            let idx = hit_cursor;
            hit_cursor += 1;
            let kbd_focused = ui_state.selected_idx == Some(idx);
            let key = ThreadKey::from_db(&item.thread_id, item.thread_type);
            let thread_title = resolve_thread_display(state, &key).title;
            let title = if !item.title.trim().is_empty() {
                item.title.trim().to_string()
            } else if !item.url.trim().is_empty() {
                item.url.trim().to_string()
            } else {
                tr(&lang, "Liên kết").to_string()
            };
            let subtitle = if !item.url.trim().is_empty() && item.url.trim() != title {
                format!("{} • {thread_title}", item.url.trim())
            } else {
                thread_title
            };
            let time_str = format_short_time(item.ts);
            let open_target = normalize_open_url(&item.url);

            let resp = ui
                .push_id(("search_link", link_i, &item.item_id, &item.thread_id), |ui| {
                    draw_media_search_row(
                        ui,
                        pal,
                        IconKind::Link,
                        None,
                        &title,
                        &subtitle,
                        &time_str,
                        raw_query,
                        kbd_focused,
                    )
                })
                .inner;
            if nav_moved && kbd_focused {
                resp.scroll_to_me(None);
            }
            if resp.clicked() || activate_idx == Some(idx) {
                if !pin_matches_hidden {
                    save_recent_search(runtime, raw_query);
                }
                if let Some(url) = open_target.as_ref() {
                    crate::ui::open_url_in_app_or_browser(ui.ctx(), state, runtime, url);
                } else {
                    select_thread(state, runtime, key.clone());
                    clear_global_search(state);
                    activated_any = true;
                }
            }
            resp.context_menu(|ui| {
                if let Some(url) = open_target.as_ref()
                    && ui.button(tr(&lang, "Mở liên kết")).clicked()
                {
                    save_recent_search(runtime, raw_query);
                    crate::ui::open_url_in_app_or_browser(ui.ctx(), state, runtime, url);
                    ui.close();
                }
                if !item.url.trim().is_empty()
                    && ui.button(tr(&lang, "Sao chép liên kết")).clicked()
                {
                    right_drawer::copy_text_to_clipboard(
                        state,
                        &item.url,
                        tr(&lang, "Đã sao chép liên kết."),
                        tr(&lang, "Không sao chép được liên kết"),
                    );
                    ui.close();
                }
                if ui.button(tr(&lang, "Đi tới hội thoại")).clicked() {
                    save_recent_search(runtime, raw_query);
                    select_thread(state, runtime, key.clone());
                    clear_global_search(state);
                    ui.close();
                }
            });
        }
        if link_hits.len() > SEARCH_LINKS_INITIAL {
            draw_search_expand_toggle(
                ui,
                pal,
                &lang,
                link_hits.len(),
                SEARCH_LINKS_INITIAL,
                &mut ui_state.links_expanded,
            );
        }
    }

    if activated_any {
        ui.ctx().data_mut(|d| d.remove::<SearchUiState>(search_id));
    } else {
        ui.ctx().data_mut(|d| d.insert_temp(search_id, ui_state));
    }

    ui.add_space(8.0);
}

#[allow(clippy::too_many_arguments)]
fn draw_media_search_row(
    ui: &mut egui::Ui,
    pal: &ZaloPalette,
    icon_kind: IconKind,
    badge_text: Option<&str>,
    title: &str,
    subtitle: &str,
    time_str: &str,
    highlight_query: &str,
    kbd_focused: bool,
) -> egui::Response {
    let avail_w = ui.available_width();
    let (row_rect, resp) = ui.allocate_exact_size(Vec2::new(avail_w, 60.0), Sense::click());

    if ui.is_rect_visible(row_rect) {
        let bg_idx = ui.painter().add(egui::Shape::Noop);
        let inner_rect = row_rect.shrink2(Vec2::new(12.0, 8.0));

        let mut row_ui = ui.new_child(
            UiBuilder::new()
                .max_rect(inner_rect)
                .layout(Layout::left_to_right(Align::Center)),
        );

        let (tile_rect, _) = row_ui.allocate_exact_size(Vec2::splat(42.0), Sense::hover());
        row_ui
            .painter()
            .rect_filled(tile_rect, CornerRadius::same(8), pal.selected_bg);
        if let Some(ext) = badge_text {
            row_ui.painter().text(
                tile_rect.center(),
                Align2::CENTER_CENTER,
                ext,
                FontId::new(theme::scaled_size(10.5), FontFamily::Name(FONT_BOLD.into())),
                pal.accent_blue,
            );
        } else {
            icons::paint_icon(
                row_ui.painter(),
                tile_rect.center(),
                20.0,
                icon_kind,
                pal.accent_blue,
            );
        }

        row_ui.add_space(10.0);
        row_ui.vertical(|ui| {
            let text_w = ui.available_width().max(40.0);
            let top_h = theme::scaled_size(20.0).max(20.0);
            ui.set_width(text_w);
            ui.spacing_mut().item_spacing.y = 2.0;

            ui.allocate_ui_with_layout(
                Vec2::new(text_w, top_h),
                Layout::right_to_left(Align::Center),
                |ui| {
                    if !time_str.is_empty() {
                        ui.label(theme::regular(time_str, 11.5, pal.text_muted));
                    }
                    let rem_w = ui.available_width().max(20.0);
                    ui.allocate_ui_with_layout(
                        Vec2::new(rem_w, top_h),
                        Layout::left_to_right(Align::Center),
                        |ui| {
                            let title_job = highlighted_text_job(
                                title,
                                highlight_query,
                                13.5,
                                FontFamily::Name(FONT_SEMIBOLD.into()),
                                pal.text_primary,
                                pal.accent_blue,
                            );
                            ui.add(Label::new(title_job).selectable(false).truncate());
                        },
                    );
                },
            );

            if !subtitle.is_empty() {
                let sub_job = highlighted_text_job(
                    subtitle,
                    highlight_query,
                    12.0,
                    FontFamily::Proportional,
                    pal.text_secondary,
                    pal.accent_blue,
                );
                ui.add(Label::new(sub_job).selectable(false).truncate());
            }
        });

        let highlight_rect = row_rect.shrink2(Vec2::new(4.0, 1.0));
        if resp.hovered() || kbd_focused {
            ui.painter().set(
                bg_idx,
                egui::Shape::rect_filled(highlight_rect, CornerRadius::same(8), pal.hover_bg),
            );
        }
        if kbd_focused {
            ui.painter().rect_stroke(
                highlight_rect,
                CornerRadius::same(8),
                Stroke::new(1.2, pal.accent_blue),
                StrokeKind::Inside,
            );
        }
    }

    resp.on_hover_cursor(CursorIcon::PointingHand)
}

fn draw_search_section_header(ui: &mut egui::Ui, pal: &ZaloPalette, title: &str) {
    ui.add_space(8.0);
    Frame::new()
        .inner_margin(Margin::symmetric(12, 2))
        .show(ui, |ui| {
            ui.label(theme::semibold(title, 12.5, pal.text_secondary));
        });
}

fn draw_search_expand_toggle(
    ui: &mut egui::Ui,
    pal: &ZaloPalette,
    lang: &str,
    total: usize,
    initial_limit: usize,
    expanded: &mut bool,
) {
    let label = if *expanded {
        tr(lang, "Thu gọn").to_string()
    } else {
        format!(
            "{} ({})",
            tr(lang, "Xem thêm"),
            total.saturating_sub(initial_limit)
        )
    };
    Frame::new()
        .inner_margin(Margin::symmetric(12, 2))
        .show(ui, |ui| {
            if theme::action_button(
                ui,
                true,
                egui::Button::new(theme::regular(label, 12.5, pal.accent_blue))
                    .fill(Color32::TRANSPARENT)
                    .stroke(Stroke::NONE)
                    .min_size(Vec2::new(0.0, 24.0)),
            )
            .clicked()
            {
                *expanded = !*expanded;
            }
        });
}

struct SimpleSearchRow<'a> {
    avatar_url: &'a str,
    title: &'a str,
    subtitle: &'a str,
    time_str: &'a str,
    highlight_query: &'a str,
    online: bool,
    is_cloud: bool,
    collage_tiles: Option<&'a [(Option<egui::TextureHandle>, String)]>,
    collage_total_members: usize,
    kbd_focused: bool,
}

fn draw_simple_search_row(
    ui: &mut egui::Ui,
    state: &mut AppState,
    runtime: &RuntimeHandle,
    pal: &ZaloPalette,
    row: SimpleSearchRow<'_>,
) -> egui::Response {
    let avail_w = ui.available_width();
    let (row_rect, mut resp) = ui.allocate_exact_size(Vec2::new(avail_w, 60.0), Sense::click());

    if ui.is_rect_visible(row_rect) {
        let bg_idx = ui.painter().add(egui::Shape::Noop);
        let inner_rect = row_rect.shrink2(Vec2::new(12.0, 8.0));

        let mut row_ui = ui.new_child(
            UiBuilder::new()
                .max_rect(inner_rect)
                .layout(Layout::left_to_right(Align::Center)),
        );

        let av_resp = if let Some(tiles) = row.collage_tiles {
            avatar::draw_group_collage_avatar_with_count(
                &mut row_ui,
                42.0,
                tiles,
                row.collage_total_members.max(tiles.len()),
                row.title,
            )
        } else {
            avatar::draw_avatar_on(
                &mut row_ui,
                state,
                runtime,
                pal,
                row.avatar_url,
                row.title,
                42.0,
                row.online,
                row.is_cloud,
                pal.sidebar_bg,
            )
        };
        resp |= av_resp;

        row_ui.add_space(10.0);
        row_ui.vertical(|ui| {
            let text_w = ui.available_width().max(40.0);
            let top_h = theme::scaled_size(20.0).max(20.0);
            ui.set_width(text_w);
            ui.spacing_mut().item_spacing.y = 2.0;

            ui.allocate_ui_with_layout(
                Vec2::new(text_w, top_h),
                Layout::right_to_left(Align::Center),
                |ui| {
                    if !row.time_str.is_empty() {
                        ui.label(theme::regular(row.time_str, 11.5, pal.text_muted));
                    }
                    let rem_w = ui.available_width().max(20.0);
                    ui.allocate_ui_with_layout(
                        Vec2::new(rem_w, top_h),
                        Layout::left_to_right(Align::Center),
                        |ui| {
                            let title_job = highlighted_text_job(
                                row.title,
                                row.highlight_query,
                                14.0,
                                FontFamily::Name(FONT_SEMIBOLD.into()),
                                pal.text_primary,
                                pal.accent_blue,
                            );
                            ui.add(Label::new(title_job).selectable(false).truncate());
                        },
                    );
                },
            );

            if !row.subtitle.is_empty() {
                let sub_job = highlighted_text_job(
                    row.subtitle,
                    row.highlight_query,
                    12.5,
                    FontFamily::Proportional,
                    pal.text_secondary,
                    pal.accent_blue,
                );
                ui.add(Label::new(sub_job).selectable(false).truncate());
            }
        });

        let highlight_rect = row_rect.shrink2(Vec2::new(4.0, 1.0));
        if resp.hovered() || row.kbd_focused {
            ui.painter().set(
                bg_idx,
                egui::Shape::rect_filled(highlight_rect, CornerRadius::same(8), pal.hover_bg),
            );
        }
        if row.kbd_focused {
            ui.painter().rect_stroke(
                highlight_rect,
                CornerRadius::same(8),
                Stroke::new(1.2, pal.accent_blue),
                StrokeKind::Inside,
            );
        }
    }

    resp.on_hover_cursor(CursorIcon::PointingHand)
}

fn looks_like_numeric_uid(s: &str) -> bool {
    let trimmed = s.trim();
    trimmed.len() >= 7 && trimmed.bytes().all(|b| b.is_ascii_digit())
}

fn resolve_conv_last_sender(state: &AppState, conv: &DbConversation) -> String {
    let raw_sender = conv.last_msg_sender.trim();
    let sender_uid = conv.last_msg_sender_uid.trim();
    if raw_sender == "Bạn"
        || (!state.self_uid.is_empty()
            && (raw_sender == state.self_uid || sender_uid == state.self_uid))
    {
        return "Bạn".to_string();
    }
    if conv.thread_type == thread_type::GROUP {
        let tmap_key = AppState::thread_map_key(&conv.thread_id, ThreadType::Group);
        if !sender_uid.is_empty() {
            let mut fallback = if !raw_sender.is_empty() && !looks_like_numeric_uid(raw_sender) {
                raw_sender.to_string()
            } else {
                String::new()
            };
            if fallback.is_empty()
                && let Some(grp) = state.groups.get(&conv.thread_id)
                && let Some(member) = grp.members.iter().find(|m| m.uid == sender_uid)
                && !member.display_name.trim().is_empty()
                && !looks_like_numeric_uid(member.display_name.trim())
            {
                fallback = member.display_name.trim().to_string();
            }
            if fallback.is_empty()
                && let Some(msgs) = state.messages_by_thread.get(&tmap_key)
                && let Some(found) = msgs.iter().rev().find(|m| {
                    !m.is_deleted
                        && m.uid_from == sender_uid
                        && !m.sender_name.trim().is_empty()
                        && !looks_like_numeric_uid(m.sender_name.trim())
                })
            {
                fallback = found.sender_name.trim().to_string();
            }
            let resolved = state.user_display_label(
                sender_uid,
                if fallback.is_empty() {
                    sender_uid
                } else {
                    fallback.as_str()
                },
            );
            if !resolved.is_empty() && !looks_like_numeric_uid(&resolved) {
                return resolved;
            }
        }
        if let Some(msgs) = state.messages_by_thread.get(&tmap_key) {
            let matched = if !conv.last_msg_id.is_empty() {
                msgs.iter().rev().find(|m| {
                    !m.is_deleted
                        && (m.msg_id == conv.last_msg_id || m.cli_msg_id == conv.last_msg_id)
                })
            } else {
                msgs.iter().rev().find(|m| !m.is_deleted)
            };
            if let Some(m) = matched {
                if m.is_self || (!state.self_uid.is_empty() && m.uid_from == state.self_uid) {
                    return "Bạn".to_string();
                }
                if !m.uid_from.is_empty() {
                    let msg_name = m.sender_name.trim();
                    let fallback = if !raw_sender.is_empty() && !looks_like_numeric_uid(raw_sender) {
                        raw_sender
                    } else if !msg_name.is_empty() && !looks_like_numeric_uid(msg_name) {
                        msg_name
                    } else if !raw_sender.is_empty() {
                        raw_sender
                    } else {
                        msg_name
                    };
                    return state.user_display_label(&m.uid_from, fallback);
                }
            }
        }
        if !raw_sender.is_empty() {
            if state.users.contains_key(raw_sender) {
                return state.user_display_label(raw_sender, raw_sender);
            }
            if let Some(grp) = state.groups.get(&conv.thread_id) {
                if let Some(member) = grp.members.iter().find(|m| m.uid == raw_sender) {
                    let member_name = member.display_name.trim();
                    if !member_name.is_empty() && !looks_like_numeric_uid(member_name) {
                        return state.user_display_label(&member.uid, member_name);
                    }
                    if state.users.contains_key(&member.uid) {
                        return state.user_display_label(&member.uid, member_name);
                    }
                }
                let mut matched_uid = None;
                let mut ambiguous = false;
                for member in &grp.members {
                    if member.display_name.trim() == raw_sender {
                        if matched_uid.is_some() {
                            ambiguous = true;
                            break;
                        }
                        matched_uid = Some(member.uid.as_str());
                    }
                }
                if !ambiguous && let Some(uid) = matched_uid {
                    return state.user_display_label(uid, raw_sender);
                }
            }
            if looks_like_numeric_uid(raw_sender)
                && let Some(msgs) = state.messages_by_thread.get(&tmap_key)
                && let Some(found) = msgs.iter().rev().find(|m| {
                    !m.is_deleted
                        && m.uid_from == raw_sender
                        && !m.sender_name.trim().is_empty()
                        && !looks_like_numeric_uid(m.sender_name.trim())
                })
            {
                return state.user_display_label(raw_sender, found.sender_name.trim());
            }
        }
    }
    raw_sender.to_string()
}

#[cfg(test)]
fn format_conv_preview(state: &AppState, conv: &DbConversation) -> String {
    if conv.last_msg_preview.is_empty() {
        return String::new();
    }
    let sender = resolve_conv_last_sender(state, conv);
    format_conv_preview_with_sender(state, conv, &sender)
}

fn format_conv_preview_with_sender(
    state: &AppState,
    conv: &DbConversation,
    sender: &str,
) -> String {
    let lang = &state.settings.ui_language;
    let raw: String = conv
        .last_msg_preview
        .chars()
        .map(|ch| if ch == '\n' || ch == '\r' { ' ' } else { ch })
        .collect();
    if raw.is_empty() {
        return String::new();
    }
    let body = if is_raw_bubble_placeholder(&raw) {
        let tkey = ThreadKey::from_db(&conv.thread_id, conv.thread_type);
        let tmap_key = AppState::thread_map_key(&tkey.thread_id, tkey.thread_type);
        state
            .messages_by_thread
            .get(&tmap_key)
            .and_then(|msgs| {
                if !conv.last_msg_id.is_empty() {
                    msgs.iter().rev().find(|m| {
                        !m.is_deleted
                            && (m.msg_id == conv.last_msg_id || m.cli_msg_id == conv.last_msg_id)
                    })
                } else {
                    msgs.iter().rev().find(|m| !m.is_deleted)
                }
            })
            .map(|msg| format_search_message_preview(msg, lang))
            .filter(|s| {
                let t = s.trim();
                !t.is_empty()
                    && !t.eq_ignore_ascii_case("sendbubblemessage")
                    && !(t.starts_with("[{") && t.ends_with("}]"))
            })
            .unwrap_or_else(|| tr(lang, "[Tin nhắn]").to_string())
    } else {
        raw
    };
    if sender == "Bạn" {
        format!("{}: {body}", tr(lang, "Bạn"))
    } else if conv.thread_type == thread_type::GROUP
        && !sender.is_empty()
        && !looks_like_numeric_uid(sender)
    {
        format!("{sender}: {body}")
    } else {
        body
    }
}

fn conv_is_oa_verified(state: &AppState, uid: &str) -> bool {
    if let Some(u) = state.users.get(uid) {
        if zalo_proto::is_oa_verified_type(u.account_type) {
            return true;
        }
        if !u.oa_info_json.trim().is_empty()
            && let Ok(o) = serde_json::from_str::<serde_json::Value>(&u.oa_info_json)
            && (o.get("isVerified").and_then(|v| v.as_bool()).unwrap_or(false)
                || o.get("verified").and_then(|v| v.as_bool()).unwrap_or(false)
                || o.get("accountType")
                    .or_else(|| o.get("account_type"))
                    .and_then(|v| v.as_i64())
                    .is_some_and(|t| zalo_proto::is_oa_verified_type(t as i32)))
        {
            return true;
        }
    }
    let tmap_key = AppState::thread_map_key(uid, ThreadType::User);
    let Some(msgs) = state.messages_by_thread.get(&tmap_key) else {
        return false;
    };
    for m in msgs {
        if !m.extra_json.contains("oaInfo")
            && !m.extra_json.contains("accountType")
            && !m.extra_json.contains("account_type")
        {
            continue;
        }
        if let Ok(val) = serde_json::from_str::<serde_json::Value>(&m.extra_json) {
            let oa = val
                .get("oaInfo")
                .or_else(|| val.get("propertyExt").and_then(|p| p.get("oaInfo")));
            let matched = oa.is_some_and(|o| {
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
                .is_some_and(|t| zalo_proto::is_oa_verified_type(t as i32));
            if matched {
                return true;
            }
        }
    }
    false
}

fn conv_is_oa_verified_cached(ctx: &egui::Context, state: &AppState, uid: &str) -> bool {
    let tmap_key = AppState::thread_map_key(uid, ThreadType::User);
    let rev_key = (state.users.len(), state.thread_msg_rev(&tmap_key));
    let cache_id = egui::Id::unique(("conv_oa_ver_cache", uid));
    if let Some((cached_users_len, cached_rev, verified)) =
        ctx.data(|d| d.get_temp::<(usize, u64, bool)>(cache_id))
        && (cached_users_len, cached_rev) == rev_key
    {
        return verified;
    }
    let verified = conv_is_oa_verified(state, uid);
    ctx.data_mut(|d| d.insert_temp(cache_id, (rev_key.0, rev_key.1, verified)));
    verified
}

pub(crate) struct PreparedStatusPill {
    pub(crate) label: String,
    pub(crate) color: Color32,
    pub(crate) galley: std::sync::Arc<egui::Galley>,
    pub(crate) width: f32,
}

pub(crate) fn status_badge_color(tone: StatusBadgeTone, pal: &ZaloPalette) -> Color32 {
    match tone {
        StatusBadgeTone::Danger => pal.danger_red,
        StatusBadgeTone::Accent => pal.accent_blue,
        StatusBadgeTone::Warning => pal.pin_amber,
        StatusBadgeTone::Success => pal.online_text,
        StatusBadgeTone::Muted => pal.text_muted,
    }
}

pub(crate) fn prepare_compact_status_pills(
    ui: &egui::Ui,
    badges: &[UserStatusBadge],
    max_total_w: f32,
    item_spacing: f32,
    pal: &ZaloPalette,
) -> (Vec<PreparedStatusPill>, f32) {
    let mut pills = Vec::new();
    let mut used_w = 0.0_f32;
    let mut budget = max_total_w.max(0.0);
    for badge in badges {
        let color = status_badge_color(badge.tone, pal);
        let mut job = LayoutJob::single_section(
            badge.label.clone(),
            TextFormat {
                font_id: FontId::new(
                    theme::scaled_size(9.5),
                    FontFamily::Name(FONT_SEMIBOLD.into()),
                ),
                color,
                ..Default::default()
            },
        );
        job.wrap = egui::text::TextWrapping {
            max_width: 82.0,
            max_rows: 1,
            break_anywhere: true,
            overflow_character: Some('…'),
        };
        let galley = ui.fonts_mut(|f| f.layout_job(job));
        let pill_w = (galley.size().x + 8.0).clamp(20.0, 90.0);
        let needed = pill_w + item_spacing;
        if needed > budget {
            continue;
        }
        budget -= needed;
        used_w += needed;
        pills.push(PreparedStatusPill {
            label: badge.label.clone(),
            color,
            galley,
            width: pill_w,
        });
    }
    (pills, used_w)
}

pub(crate) fn paint_compact_status_pills(ui: &mut egui::Ui, pills: Vec<PreparedStatusPill>) {
    for pill in pills {
        let (pill_rect, pill_resp) =
            ui.allocate_exact_size(Vec2::new(pill.width, 15.0), Sense::hover());
        ui.painter().rect(
            pill_rect,
            CornerRadius::same(4),
            pill.color.gamma_multiply(0.14),
            Stroke::new(0.8, pill.color.gamma_multiply(0.42)),
            StrokeKind::Inside,
        );
        ui.painter().galley(
            Pos2::new(
                pill_rect.left() + 4.0,
                pill_rect.center().y - pill.galley.size().y * 0.5,
            ),
            pill.galley,
            pill.color,
        );
        pill_resp.on_hover_text(pill.label);
    }
}

pub(crate) fn resolve_conv_emoji_status(
    state: &AppState,
    uid: &str,
) -> Option<(String, Option<String>)> {
    let st = state.emoji_statuses.get(uid)?;
    if st.duration > 0 && st.created_time > 0 {
        let now_s = Utc::now().timestamp();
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
    Some((
        tr(&state.settings.ui_language, "Trạng thái").to_string(),
        thumb_url,
    ))
}

fn typing_preview_label(
    state: &AppState,
    conv: &DbConversation,
    tmap_key: &str,
) -> Option<String> {
    if !state.settings.show_typing_indicator {
        return None;
    }
    let typers_map = state.typing_by_thread.get(tmap_key)?;
    if typers_map.is_empty() {
        return None;
    }
    let lang = state.settings.ui_language.as_str();
    if conv.thread_type != thread_type::GROUP {
        return Some(tr(lang, "Đang nhập...").to_string());
    }
    let mut typers: Vec<_> = typers_map.values().collect();
    typers.sort_by(|a, b| a.uid.cmp(&b.uid));
    let names: Vec<String> = typers
        .into_iter()
        .filter_map(|t| {
            let dn = t.display_name.trim();
            let label = if !dn.is_empty() {
                state.user_display_label(&t.uid, dn)
            } else {
                let resolved = state.user_display_label(&t.uid, "");
                if resolved == t.uid {
                    String::new()
                } else {
                    resolved
                }
            };
            (!label.is_empty()).then_some(label)
        })
        .collect();
    match names.len() {
        0 => Some(tr(lang, "Đang nhập...").to_string()),
        1 => Some(format!("{} {}", names[0], tr(lang, "đang nhập..."))),
        n => Some(format!(
            "{} {} {} {}",
            names[0],
            tr(lang, "và"),
            n - 1,
            tr(lang, "người khác đang nhập...")
        )),
    }
}

fn ensure_group_collage_textures(state: &mut AppState, runtime: &RuntimeHandle, group_id: &str) {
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

fn draw_single_line_preview_with_emojis(
    ui: &mut egui::Ui,
    state: &mut AppState,
    pal: &ZaloPalette,
    preview: &str,
    size: Vec2,
    unread: bool,
    parse_ascii: bool,
) {
    let (row_rect, _) = ui.allocate_exact_size(size, Sense::hover());
    if !ui.is_rect_visible(row_rect) {
        return;
    }

    let color = if unread {
        pal.text_primary
    } else {
        pal.text_secondary
    };
    let font_id = if unread {
        FontId::new(
            theme::scaled_size(12.5),
            FontFamily::Name(FONT_SEMIBOLD.into()),
        )
    } else {
        FontId::proportional(theme::scaled_size(12.5))
    };
    let icon_sz = theme::scaled_size(16.0);
    let cy = row_rect.center().y;
    let spans = crate::ui::zalo_emoji_data::find_zalo_emoji_spans(preview, parse_ascii);

    let mut clipped_ui = ui.new_child(UiBuilder::new().max_rect(row_rect));
    clipped_ui.set_clip_rect(row_rect);

    let mut x = row_rect.left();
    let mut cursor = 0usize;

    let paint_plain = |cui: &egui::Ui, cur_x: &mut f32, seg: &str| -> bool {
        if seg.is_empty() {
            return true;
        }
        let avail = row_rect.right() - *cur_x;
        if avail <= 1.0 {
            return false;
        }
        let galley = cui
            .painter()
            .layout_no_wrap(seg.to_string(), font_id.clone(), color);
        let g_w = galley.size().x;
        let g_h = galley.size().y;
        if *cur_x + g_w <= row_rect.right() {
            cui.painter()
                .galley(Pos2::new(*cur_x, cy - g_h * 0.5), galley, color);
            *cur_x += g_w;
            true
        } else {
            let mut job = LayoutJob::single_section(
                seg.to_string(),
                TextFormat {
                    font_id: font_id.clone(),
                    color,
                    ..Default::default()
                },
            );
            job.wrap = egui::text::TextWrapping {
                max_width: avail.max(1.0),
                max_rows: 1,
                break_anywhere: true,
                overflow_character: Some('…'),
            };
            let trunc = cui.fonts_mut(|f| f.layout_job(job));
            cui.painter().galley(
                Pos2::new(*cur_x, cy - trunc.size().y * 0.5),
                trunc,
                color,
            );
            false
        }
    };

    for span in &spans {
        if span.start > cursor && !paint_plain(&clipped_ui, &mut x, &preview[cursor..span.start]) {
            return;
        }
        if x + icon_sz + 1.0 <= row_rect.right() {
            crate::ui::chat_view::paint_zalo_emoji_or_fallback(
                &clipped_ui,
                state,
                Pos2::new(x + icon_sz * 0.5, cy),
                16.0,
                &preview[span.start..span.end],
                color,
            );
            x += icon_sz + 2.0;
            cursor = span.end;
        } else {
            if x + 2.0 < row_rect.right() {
                let ell = clipped_ui.painter().layout_no_wrap(
                    "…".to_string(),
                    font_id.clone(),
                    color,
                );
                clipped_ui.painter().galley(
                    Pos2::new(x, cy - ell.size().y * 0.5),
                    ell,
                    color,
                );
            }
            return;
        }
    }

    if cursor < preview.len() {
        let _ = paint_plain(&clipped_ui, &mut x, &preview[cursor..]);
    }
}

fn draw_conversation_row(
    ui: &mut egui::Ui,
    state: &mut AppState,
    runtime: &RuntimeHandle,
    pal: &ZaloPalette,
    conv: &DbConversation,
) {
    draw_conversation_row_inner(ui, state, runtime, pal, conv, false, None);
}

fn draw_conversation_row_inner(
    ui: &mut egui::Ui,
    state: &mut AppState,
    runtime: &RuntimeHandle,
    pal: &ZaloPalette,
    conv: &DbConversation,
    kbd_focused: bool,
    highlight_query: Option<&str>,
) -> (egui::Response, bool) {
    let lang = state.settings.ui_language.clone();
    let key = ThreadKey::from_db(&conv.thread_id, conv.thread_type);
    let is_selected = state.selected_thread.as_ref() == Some(&key);
    let more_popup_id = ui.make_persistent_id(("conv_more_popup", &conv.thread_id, conv.thread_type));
    let more_popup_open = Popup::is_id_open(ui.ctx(), more_popup_id);
    let dark = theme::resolve_dark_mode(state.theme);

    let avail_w = ui.available_width();
    let row_h = conv_row_height();
    let (row_rect, mut resp) = ui.allocate_exact_size(Vec2::new(avail_w, row_h), Sense::click());
    let pointer_in_row = ui.rect_contains_pointer(row_rect);
    let dragging_files = ui.input(|i| !i.raw.hovered_files.is_empty());
    let is_drop_target = dragging_files && pointer_in_row;
    if is_drop_target {
        state.drop_target_thread = Some(key.clone());
    }

    let mut more_btn_clicked = false;
    let mut more_btn_hovered = false;
    let title = if conv.is_cloud {
        tr(&lang, "Cloud của tôi").to_string()
    } else if conv.thread_type == thread_type::USER {
        state.user_display_label(&conv.thread_id, &conv.title)
    } else if !conv.title.is_empty() {
        conv.title.clone()
    } else {
        conv.thread_id.clone()
    };
    let mut a11y_label = title.clone();

    if ui.is_rect_visible(row_rect) {
        let bg_idx = ui.painter().add(egui::Shape::Noop);
        let row_bg = if is_drop_target || is_selected {
            pal.selected_bg
        } else if pointer_in_row || more_popup_open || kbd_focused {
            pal.hover_bg
        } else if conv.is_pinned {
            pal.pinned_bg
        } else {
            pal.sidebar_bg
        };
        let inner_rect = row_rect.shrink2(Vec2::new(12.0, 8.0));

        let mut row_ui = ui.new_child(
            UiBuilder::new()
                .max_rect(inner_rect)
                .layout(Layout::left_to_right(Align::Center)),
        );

        let now_ms = Utc::now().timestamp_millis();
        let is_direct_user = conv.thread_type == thread_type::USER
            && !conv.is_cloud
            && conv.thread_id != state.self_uid
            && conv.thread_id != state.send2me_id;
        let presence = if is_direct_user {
            state.resolve_user_presence(&conv.thread_id, now_ms)
        } else {
            UserPresenceStatus::Unknown
        };
        let is_online = is_direct_user
            && conv.thread_id != state.self_uid
            && matches!(presence, UserPresenceStatus::Online { .. });
        let is_close_friend = is_direct_user
            && (state.close_friend_uids.contains(&conv.thread_id)
                || state
                    .users
                    .get(&conv.thread_id)
                    .is_some_and(|u| u.is_close_friend));
        let is_oa_verified =
            is_direct_user && conv_is_oa_verified_cached(ui.ctx(), state, &conv.thread_id);
        let status_badges: Vec<UserStatusBadge> = if is_direct_user {
            let verified_lbl = tr(&lang, "Đã xác thực");
            let oa_lbl = tr(&lang, "Official Account");
            let close_lbl = tr(&lang, "Bạn thân");
            state
                .collect_user_status_badges(&conv.thread_id, conv.is_cloud, false, &lang)
                .into_iter()
                .filter(|b| {
                    b.label != verified_lbl
                        && b.label != close_lbl
                        && !(is_oa_verified && b.label == oa_lbl)
                })
                .collect()
        } else {
            Vec::new()
        };
        let is_e2ee_enabled = !conv.is_cloud
            && matches!(conv.thread_type, thread_type::USER | thread_type::GROUP)
            && state.e2ee.is_thread_enabled(
                &conv.thread_id,
                conv.thread_type == thread_type::GROUP,
            );
        let emoji_status = if is_direct_user {
            resolve_conv_emoji_status(state, &conv.thread_id)
        } else {
            None
        };
        let emoji_status_tex = emoji_status
            .as_ref()
            .and_then(|(_, url_opt)| url_opt.as_deref())
            .and_then(|url| {
                let key = avatar::image_key_for_url("emoji_status", url);
                avatar::ensure_image_texture(state, runtime, &key, url)
            });
        let av_resp = if conv.thread_type == thread_type::GROUP && conv.avatar.trim().is_empty() {
            ensure_group_collage_textures(state, runtime, &conv.thread_id);
            let tiles = state.group_member_tiles(&conv.thread_id);
            let total_members = state
                .groups
                .get(&conv.thread_id)
                .map(|g| g.total_member.max(0) as usize)
                .unwrap_or(tiles.len());
            avatar::draw_group_collage_avatar_with_count(
                &mut row_ui,
                48.0,
                &tiles,
                total_members.max(tiles.len()),
                &title,
            )
        } else {
            let fallback_avatar = (conv.avatar.trim().is_empty() && is_direct_user)
                .then(|| {
                    state
                        .users
                        .get(&conv.thread_id)
                        .map(|u| u.avatar.trim())
                        .filter(|a| !a.is_empty())
                        .map(str::to_string)
                })
                .flatten();
            let effective_avatar = fallback_avatar
                .as_deref()
                .unwrap_or(conv.avatar.as_str());
            avatar::draw_avatar_on(
                &mut row_ui,
                state,
                runtime,
                pal,
                effective_avatar,
                &title,
                48.0,
                is_online,
                conv.is_cloud,
                row_bg,
            )
        };
        let av_resp = if let Some((presence_label, _)) = format_user_presence_label(&presence, &lang)
        {
            av_resp.on_hover_text(presence_label)
        } else {
            av_resp
        };
        resp |= av_resp;

        row_ui.add_space(10.0);

        let has_draft = !is_selected && state.has_draft(&key);
        let draft_summary = if has_draft {
            state.drafts.get(&key).and_then(|d| {
                let cleaned: String = d
                    .text
                    .trim()
                    .chars()
                    .map(|c| if c == '\n' || c == '\r' { ' ' } else { c })
                    .collect();
                if !cleaned.is_empty() {
                    Some(cleaned)
                } else if !d.attachments.is_empty() {
                    Some(format!("[{} {}]", d.attachments.len(), tr(&lang, "tệp đính kèm")))
                } else if d.reply_to.is_some() {
                    Some(tr(&lang, "[Đang trả lời]").to_string())
                } else {
                    None
                }
            })
        } else {
            None
        };

        let matched_labels: Vec<(Color32, String)> = {
            let label_ids = state.cached_conv_label_ids(conv).to_vec();
            label_ids
                .into_iter()
                .filter_map(|lid| {
                    state.labels.iter().find(|l| l.id == lid).map(|l| {
                        (
                            parse_hex_color(&l.color, pal.accent_blue),
                            label_display_text(l),
                        )
                    })
                })
                .collect()
        };
        let label_names_tooltip = matched_labels
            .iter()
            .map(|(_, name)| name.as_str())
            .collect::<Vec<_>>()
            .join(", ");

        row_ui.vertical(|ui| {
            let text_w = ui.available_width().max(40.0);
            let top_h = theme::scaled_size(24.0).max(24.0);
            let bot_h = theme::scaled_size(19.0).max(19.0);
            let line_gap = 2.0;
            let top_pad = ((inner_rect.height() - (top_h + line_gap + bot_h)) * 0.5).max(0.0);
            ui.set_width(text_w);
            ui.spacing_mut().item_spacing.y = line_gap;
            if top_pad > 0.0 {
                ui.add_space(top_pad);
            }

            let time_str = format_short_time(conv.last_msg_ts);
            let show_more_btn = pointer_in_row || more_popup_open;

            ui.allocate_ui_with_layout(
                Vec2::new(text_w, top_h),
                Layout::right_to_left(Align::Center),
                |ui| {
                ui.spacing_mut().item_spacing.x = 5.0;

                if show_more_btn {
                    let more_tip = tr(&lang, "Thêm");
                    let more_resp = icons::icon_button(
                        ui,
                        Vec2::splat(24.0),
                        14.0,
                        IconKind::MoreHorizontal,
                        pal.text_secondary,
                        Color32::TRANSPARENT,
                        pal.selected_bg,
                        pal.selected_bg,
                        more_popup_open,
                        6.0,
                        more_tip,
                    );
                    more_resp.widget_info(|| {
                        egui::WidgetInfo::labeled(egui::Role::Button, true, more_tip)
                    });
                    more_btn_clicked = more_resp.clicked();
                    more_btn_hovered = more_resp.hovered();
                    Popup::menu(&more_resp)
                        .id(more_popup_id)
                        .frame(menu_frame(ui, pal, dark))
                        .width(214.0)
                        .show(|ui| {
                            draw_conv_action_menu(ui, state, runtime, pal, conv, &key);
                        });
                } else if !time_str.is_empty() {
                    ui.label(theme::regular(time_str, 11.5, pal.text_muted));
                }

                if conv.is_muted {
                    let (icon_rect, _) = ui.allocate_exact_size(Vec2::splat(14.0), Sense::hover());
                    icons::paint_icon(
                        ui.painter(),
                        icon_rect.center(),
                        13.0,
                        IconKind::BellOff,
                        pal.text_muted,
                    );
                }
                if conv.auto_delete_ttl > 0 {
                    let (icon_rect, icon_resp) =
                        ui.allocate_exact_size(Vec2::splat(14.0), Sense::hover());
                    icons::paint_icon(
                        ui.painter(),
                        icon_rect.center(),
                        12.5,
                        IconKind::Timer,
                        pal.accent_blue,
                    );
                    icon_resp.on_hover_text(format!(
                        "{}: {}",
                        tr(&lang, "Tin nhắn tự xóa"),
                        tr(&lang, format_ttl_label(conv.auto_delete_ttl))
                    ));
                }
                if conv.is_hidden {
                    let (icon_rect, icon_resp) =
                        ui.allocate_exact_size(Vec2::splat(14.0), Sense::hover());
                    icons::paint_icon(
                        ui.painter(),
                        icon_rect.center(),
                        12.0,
                        IconKind::Lock,
                        pal.hidden_lock_accent,
                    );
                    icon_resp.on_hover_text(tr(&lang, "Trò chuyện ẩn"));
                }
                if conv.is_pinned {
                    let (icon_rect, _) = ui.allocate_exact_size(Vec2::splat(14.0), Sense::hover());
                    icons::paint_icon(
                        ui.painter(),
                        icon_rect.center(),
                        13.0,
                        IconKind::Pin,
                        pal.pin_amber,
                    );
                }

                let rem_w = ui.available_width().max(20.0);
                ui.allocate_ui_with_layout(
                    Vec2::new(rem_w, top_h),
                    Layout::left_to_right(Align::Center),
                    |ui| {
                        ui.spacing_mut().item_spacing.x = 4.0;
                        let e2ee_reserve = if is_e2ee_enabled { 17.0 } else { 0.0 };
                        let star_reserve = if is_close_friend { 17.0 } else { 0.0 };
                        let oa_reserve = if is_oa_verified { 20.0 } else { 0.0 };
                        let es_reserve = if emoji_status.is_some() { 18.0 } else { 0.0 };
                        let pill_budget = (rem_w
                            - e2ee_reserve
                            - star_reserve
                            - oa_reserve
                            - es_reserve
                            - 64.0)
                            .max(0.0);
                        let (status_pills, badge_reserve) =
                            prepare_compact_status_pills(ui, &status_badges, pill_budget, 4.0, pal);
                        let title_max_w = (rem_w
                            - e2ee_reserve
                            - star_reserve
                            - oa_reserve
                            - es_reserve
                            - badge_reserve)
                            .max(20.0);
                        let base_family = if conv.unread_count > 0 {
                            FontFamily::Name(FONT_BOLD.into())
                        } else {
                            FontFamily::Name(FONT_SEMIBOLD.into())
                        };
                        let mut title_job = highlighted_text_job(
                            &title,
                            highlight_query.unwrap_or(""),
                            14.0,
                            base_family,
                            pal.text_primary,
                            pal.accent_blue,
                        );
                        title_job.wrap = egui::text::TextWrapping {
                            max_width: title_max_w,
                            max_rows: 1,
                            break_anywhere: true,
                            overflow_character: Some('…'),
                        };
                        ui.add(Label::new(title_job).selectable(false));
                        if is_oa_verified {
                            let (oa_rect, oa_resp) =
                                ui.allocate_exact_size(Vec2::new(16.0, 14.0), Sense::hover());
                            ui.painter().circle_filled(
                                oa_rect.center(),
                                6.5,
                                pal.accent_blue,
                            );
                            icons::paint_icon(
                                ui.painter(),
                                oa_rect.center(),
                                9.0,
                                IconKind::Check,
                                Color32::WHITE,
                            );
                            oa_resp.on_hover_text(tr(&lang, "Official Account đã xác thực"));
                        }
                        if is_close_friend {
                            let (star_rect, star_resp) =
                                ui.allocate_exact_size(Vec2::splat(13.0), Sense::hover());
                            paint_star_badge(ui.painter(), star_rect.center(), 5.5, pal.pin_amber);
                            star_resp.on_hover_text(tr(&lang, "Bạn thân"));
                        }
                        if is_e2ee_enabled {
                            let (lock_rect, lock_resp) =
                                ui.allocate_exact_size(Vec2::splat(13.0), Sense::hover());
                            icons::paint_icon(
                                ui.painter(),
                                lock_rect.center(),
                                11.5,
                                IconKind::Lock,
                                pal.online_text,
                            );
                            lock_resp.on_hover_text(tr(&lang, "Mã hóa đầu cuối"));
                        }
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
                    },
                );
            });

            let tmap_key = AppState::thread_map_key(&conv.thread_id, key.thread_type);
            let typing_text = typing_preview_label(state, conv, &tmap_key);
            let missing_uid_cand = if !conv.last_msg_sender_uid.trim().is_empty() {
                conv.last_msg_sender_uid.trim()
            } else {
                conv.last_msg_sender.trim()
            };
            let need_group_sender_check = conv.thread_type == thread_type::GROUP
                && looks_like_numeric_uid(missing_uid_cand);
            let need_plain_preview = typing_text.is_none()
                && draft_summary.is_none()
                && !conv.last_msg_preview.is_empty();
            let last_sender = if need_group_sender_check || need_plain_preview {
                Some(resolve_conv_last_sender(state, conv))
            } else {
                None
            };
            if need_group_sender_check
                && last_sender.as_deref().is_some_and(looks_like_numeric_uid)
            {
                let missing_uid = missing_uid_cand.to_string();
                let req_id = egui::Id::unique("conv_sender_fetch_requested");
                let should_fetch = ui.ctx().data_mut(|d| {
                    let set = d.get_temp_mut_or_default::<HashSet<String>>(req_id);
                    set.insert(missing_uid.clone())
                });
                if should_fetch {
                    runtime.send(UiCommand::FetchUserProfile(missing_uid));
                }
            }

            ui.allocate_ui_with_layout(
                Vec2::new(text_w, bot_h),
                Layout::right_to_left(Align::Center),
                |ui| {
                ui.spacing_mut().item_spacing.x = 6.0;
                if conv.unread_count > 0 {
                    let badge_w = if conv.unread_count > 99 {
                        26.0
                    } else if conv.unread_count >= 10 {
                        21.0
                    } else {
                        18.0
                    };
                    let badge_bg = if conv.is_muted {
                        pal.muted_badge_bg
                    } else {
                        pal.unread_badge_bg
                    };
                    let (badge_rect, _) =
                        ui.allocate_exact_size(Vec2::new(badge_w, 18.0), Sense::hover());
                    avatar::draw_badge_count(
                        ui,
                        Pos2::new(badge_rect.right(), badge_rect.center().y),
                        conv.unread_count,
                        badge_bg,
                    );
                    if conv.thread_type == thread_type::GROUP && conv.unread_mentions > 0 {
                        let (mention_rect, mention_resp) =
                            ui.allocate_exact_size(Vec2::new(18.0, 18.0), Sense::hover());
                        let pill_rect =
                            Rect::from_center_size(mention_rect.center(), Vec2::new(18.0, 16.0));
                        ui.painter()
                            .rect_filled(pill_rect, CornerRadius::same(8), pal.unread_badge_bg);
                        ui.painter().text(
                            Pos2::new(pill_rect.center().x, pill_rect.center().y - 0.5),
                            Align2::CENTER_CENTER,
                            "@",
                            FontId::new(
                                theme::scaled_size(10.5),
                                FontFamily::Name(FONT_BOLD.into()),
                            ),
                            Color32::WHITE,
                        );
                        mention_resp.on_hover_text(tr(&lang, "Bạn được nhắc đến"));
                    }
                }

                if matched_labels.len() > 2 {
                    let overflow_text = format!("+{}", matched_labels.len() - 2);
                    let mut job = LayoutJob::single_section(
                        overflow_text,
                        TextFormat {
                            font_id: FontId::new(
                                theme::scaled_size(10.0),
                                FontFamily::Name(FONT_SEMIBOLD.into()),
                            ),
                            color: pal.text_secondary,
                            ..Default::default()
                        },
                    );
                    job.wrap.max_rows = 1;
                    let galley = ui.fonts_mut(|f| f.layout_job(job));
                    let pill_w = (galley.size().x + 8.0).max(20.0);
                    let (pill_rect, pill_resp) =
                        ui.allocate_exact_size(Vec2::new(pill_w, 16.0), Sense::hover());
                    ui.painter().rect(
                        pill_rect,
                        CornerRadius::same(4),
                        pal.input_bg,
                        Stroke::new(0.8, pal.border),
                        StrokeKind::Inside,
                    );
                    ui.painter().galley(
                        Pos2::new(
                            pill_rect.center().x - galley.size().x * 0.5,
                            pill_rect.center().y - galley.size().y * 0.5,
                        ),
                        galley,
                        pal.text_secondary,
                    );
                    if !label_names_tooltip.is_empty() {
                        pill_resp.on_hover_text(&label_names_tooltip);
                    }
                }
                for (color, name) in matched_labels.iter().take(2).rev() {
                    let mut job = LayoutJob::single_section(
                        name.clone(),
                        TextFormat {
                            font_id: FontId::new(
                                theme::scaled_size(10.0),
                                FontFamily::Name(FONT_SEMIBOLD.into()),
                            ),
                            color: *color,
                            ..Default::default()
                        },
                    );
                    job.wrap = egui::text::TextWrapping {
                        max_width: 56.0,
                        max_rows: 1,
                        break_anywhere: true,
                        overflow_character: Some('…'),
                    };
                    let galley = ui.fonts_mut(|f| f.layout_job(job));
                    let pill_w = (galley.size().x + 8.0).clamp(22.0, 64.0);
                    let (pill_rect, pill_resp) =
                        ui.allocate_exact_size(Vec2::new(pill_w, 16.0), Sense::hover());
                    ui.painter().rect(
                        pill_rect,
                        CornerRadius::same(4),
                        color.gamma_multiply(0.16),
                        Stroke::new(0.8, color.gamma_multiply(0.45)),
                        StrokeKind::Inside,
                    );
                    ui.painter().galley(
                        Pos2::new(
                            pill_rect.left() + 4.0,
                            pill_rect.center().y - galley.size().y * 0.5,
                        ),
                        galley,
                        *color,
                    );
                    pill_resp.on_hover_text(name);
                }

                let rem_w = ui.available_width().max(20.0);
                let preview_px = theme::scaled_size(12.5);
                let plain_preview = if typing_text.is_none() && draft_summary.is_none() {
                    Some(format_conv_preview_with_sender(
                        state,
                        conv,
                        last_sender.as_deref().unwrap_or(""),
                    ))
                } else {
                    None
                };
                let preview_a11y: std::borrow::Cow<'_, str> =
                    if let Some(typing_lbl) = typing_text.as_deref() {
                        std::borrow::Cow::Borrowed(typing_lbl)
                    } else if let Some(draft_text) = draft_summary.as_deref() {
                        std::borrow::Cow::Owned(format!(
                            "{} {draft_text}",
                            tr(&lang, "[Chưa gửi]")
                        ))
                    } else {
                        std::borrow::Cow::Borrowed(plain_preview.as_deref().unwrap_or(""))
                    };
                let mut a11y_parts = vec![title.as_str()];
                let unread_a11y;
                if conv.unread_count > 0 {
                    unread_a11y = format!("{} {}", conv.unread_count, tr(&lang, "tin chưa đọc"));
                    a11y_parts.push(unread_a11y.as_str());
                }
                if !preview_a11y.is_empty() {
                    a11y_parts.push(preview_a11y.as_ref());
                }
                a11y_label = a11y_parts.join(" — ");

                ui.allocate_ui_with_layout(
                    Vec2::new(rem_w, bot_h),
                    Layout::left_to_right(Align::Center),
                    |ui| {
                        if let Some(typing_lbl) = typing_text.as_deref() {
                            ui.add(
                                Label::new(
                                    RichText::new(typing_lbl)
                                        .italics()
                                        .size(preview_px)
                                        .color(pal.accent_blue),
                                )
                                .selectable(false)
                                .truncate(),
                            );
                        } else if let Some(draft_text) = draft_summary.as_deref() {
                            let mut job = LayoutJob::default();
                            job.append(
                                &format!("{} ", tr(&lang, "[Chưa gửi]")),
                                0.0,
                                TextFormat {
                                    font_id: FontId::proportional(preview_px),
                                    color: pal.danger_red,
                                    ..Default::default()
                                },
                            );
                            job.append(
                                draft_text,
                                0.0,
                                TextFormat {
                                    font_id: FontId::proportional(preview_px),
                                    color: pal.text_secondary,
                                    ..Default::default()
                                },
                            );
                            ui.add(Label::new(job).selectable(false).truncate());
                        } else {
                            let preview = plain_preview.unwrap_or_default();
                            let parse_ascii = state.settings.convert_emoticons;
                            let search_highlight_active =
                                highlight_query.is_some_and(|q| !q.trim().is_empty());
                            if !search_highlight_active
                                && crate::ui::zalo_emoji_data::contains_zalo_emoji_or_emoticon(
                                    &preview,
                                    parse_ascii,
                                )
                            {
                                draw_single_line_preview_with_emojis(
                                    ui,
                                    state,
                                    pal,
                                    &preview,
                                    Vec2::new(rem_w, bot_h),
                                    conv.unread_count > 0,
                                    parse_ascii,
                                );
                            } else {
                                let preview_rt = if conv.unread_count > 0 {
                                    theme::semibold(preview, 12.5, pal.text_primary)
                                } else {
                                    theme::regular(preview, 12.5, pal.text_secondary)
                                };
                                ui.add(Label::new(preview_rt).selectable(false).truncate());
                            }
                        }
                    },
                );
            });
        });

        let hov = motion::hover_t(
            ui.ctx(),
            resp.id,
            resp.hovered()
                || pointer_in_row
                || resp.context_menu_opened()
                || more_popup_open
                || kbd_focused,
        );
        let prs = motion::press_t(
            ui.ctx(),
            resp.id,
            resp.is_pointer_button_down_on() && !more_btn_hovered,
        );
        let sel_t = motion::bool_t(
            ui.ctx(),
            resp.id.with("sel"),
            is_selected || is_drop_target,
            motion::DUR_HOVER,
            motion::ease_out_cubic,
        );
        let base_bg = if conv.is_pinned {
            pal.pinned_bg
        } else {
            Color32::TRANSPARENT
        };
        let hover_blend = motion::lerp_color(base_bg, pal.hover_bg, hov);
        let bg_color = motion::lerp_color(hover_blend, pal.selected_bg, sel_t.max(prs * 0.6));
        let highlight_rect = row_rect.shrink2(Vec2::new(4.0, 1.0)).shrink(prs * 0.8);
        if bg_color != Color32::TRANSPARENT {
            ui.painter().set(
                bg_idx,
                egui::Shape::rect_filled(highlight_rect, CornerRadius::same(8), bg_color),
            );
        }
        motion::paint_click_ripple(ui, &resp, highlight_rect, 8.0, pal.accent_blue);
        if is_drop_target {
            ui.painter().rect_stroke(
                highlight_rect,
                CornerRadius::same(8),
                Stroke::new(1.5, pal.accent_blue),
                StrokeKind::Inside,
            );
        } else if kbd_focused {
            ui.painter().rect_stroke(
                highlight_rect,
                CornerRadius::same(8),
                Stroke::new(1.2, pal.accent_blue),
                StrokeKind::Inside,
            );
        }
    }

    resp = resp.on_hover_cursor(CursorIcon::PointingHand);
    resp.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Button, true, &a11y_label));
    if !kbd_focused && state.scroll_to_selected_conv && is_selected {
        resp.scroll_to_me(Some(Align::Center));
        state.scroll_to_selected_conv = false;
    }

    let row_clicked = resp.clicked() && !more_btn_clicked && !more_btn_hovered;
    if row_clicked {
        select_thread(state, runtime, key.clone());
    }

    resp.context_menu(|ui| {
        draw_conv_action_menu(ui, state, runtime, pal, conv, &key);
    });

    (resp, row_clicked)
}

fn draw_conv_action_menu(
    ui: &mut egui::Ui,
    state: &mut AppState,
    runtime: &RuntimeHandle,
    pal: &ZaloPalette,
    conv: &DbConversation,
    key: &ThreadKey,
) {
    let lang = state.settings.ui_language.clone();
    let pin_label = if conv.is_pinned {
        tr(&lang, "Bỏ ghim hội thoại")
    } else {
        tr(&lang, "Ghim hội thoại")
    };
    if ui.button(pin_label).clicked() {
        runtime.send(UiCommand::SetPinned {
            thread: key.clone(),
            pinned: !conv.is_pinned,
        });
        ui.close();
    }

    if conv.is_muted {
        if ui.button(tr(&lang, "Bật thông báo")).clicked() {
            runtime.send(UiCommand::SetMuted {
                thread: key.clone(),
                muted: false,
                duration: MuteDuration::Forever,
            });
            ui.close();
        }
    } else {
        ui.menu_button(tr(&lang, "Tắt thông báo"), |ui| {
            for (label, duration) in [
                ("Trong 1 giờ", MuteDuration::OneHour),
                ("Trong 4 giờ", MuteDuration::FourHours),
                ("Cho đến 8:00 sáng", MuteDuration::Until8Am),
                ("Cho đến khi mở lại", MuteDuration::Forever),
            ] {
                if ui.button(tr(&lang, label)).clicked() {
                    runtime.send(UiCommand::SetMuted {
                        thread: key.clone(),
                        muted: true,
                        duration,
                    });
                    ui.close();
                }
            }
        });
    }

    SubMenuButton::new(tr(&lang, "Phân loại"))
        .config(MenuConfig::new().close_behavior(PopupCloseBehavior::CloseOnClickOutside))
        .ui(ui, |ui| {
            if state.labels.is_empty() {
                ui.label(theme::regular(
                    tr(&lang, "Chưa có thẻ phân loại"),
                    12.5,
                    pal.text_muted,
                ));
            } else {
                let assigned = if let Some(idx) = state.conversations.iter().position(|c| {
                    c.thread_id == conv.thread_id && c.thread_type == conv.thread_type
                }) {
                    let c = &state.conversations[idx];
                    cached_label_ids_for(&mut state.conv_label_ids_cache, c).to_vec()
                } else {
                    state.cached_conv_label_ids(conv).to_vec()
                };
                let labels = state.labels.clone();
                for lbl in &labels {
                    let has_lbl = assigned.iter().any(|id| id == &lbl.id);
                    let swatch = parse_hex_color(&lbl.color, pal.accent_blue);
                    let display_lbl = label_display_text(lbl);
                    if label_menu_row(ui, pal, Some(swatch), &display_lbl, has_lbl).clicked() {
                        let mut next = assigned.clone();
                        if has_lbl {
                            next.retain(|id| id != &lbl.id);
                        } else {
                            next.push(lbl.id.clone());
                        }
                        if let Some(c) = state.conversations.iter_mut().find(|c| {
                            c.thread_id == conv.thread_id && c.thread_type == conv.thread_type
                        }) {
                            c.labels_json =
                                serde_json::to_string(&next).unwrap_or_else(|_| "[]".to_string());
                        }
                        runtime.send(UiCommand::SetConversationLabels {
                            thread: key.clone(),
                            label_ids: next,
                        });
                    }
                }
            }
            ui.separator();
            if ui
                .button(theme::regular(
                    tr(&lang, "+ Quản lý nhãn phân loại"),
                    13.0,
                    pal.accent_blue,
                ))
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

    let unread_label = if conv.unread_count > 0 {
        tr(&lang, "Đánh dấu đã đọc")
    } else {
        tr(&lang, "Đánh dấu chưa đọc")
    };
    if ui.button(unread_label).clicked() {
        runtime.send(UiCommand::MarkUnread {
            thread: key.clone(),
            unread: conv.unread_count == 0,
        });
        ui.close();
    }

    if ui.button(tr(&lang, "Mở cửa sổ riêng")).clicked() {
        runtime.send(UiCommand::OpenPopoutThread(key.clone()));
        ui.close();
    }

    if (conv.thread_type == thread_type::USER || conv.is_cloud)
        && ui.button(tr(&lang, "Xem hồ sơ")).clicked()
    {
        let is_self_or_cloud = conv.is_cloud
            || (!state.self_uid.is_empty() && conv.thread_id == state.self_uid)
            || (!state.send2me_id.is_empty() && conv.thread_id == state.send2me_id);
        state.modal = if is_self_or_cloud {
            ModalKind::ProfileAndLogout
        } else {
            ModalKind::UserProfile(conv.thread_id.clone())
        };
        ui.close();
    }

    if conv.thread_type == thread_type::USER
        && !conv.is_cloud
        && ui.button(tr(&lang, "Đổi tên gợi nhớ")).clicked()
    {
        let existing_alias = state
            .users
            .get(&conv.thread_id)
            .map(|u| u.alias.clone())
            .unwrap_or_default();
        let current_name = state.resolve_sender_real_name(&conv.thread_id, &conv.title);
        state.modal = ModalKind::AliasEdit {
            uid: conv.thread_id.clone(),
            current_name,
            alias_input: existing_alias,
            return_to_profile: false,
        };
        ui.close();
    }

    if conv.thread_type == thread_type::GROUP {
        if ui.button(tr(&lang, "Xem thông tin")).clicked() {
            select_thread(state, runtime, key.clone());
            state.right_drawer_open = true;
            ui.close();
        }
        if ui.button(tr(&lang, "Quản lý nhóm")).clicked() {
            if state.groups.contains_key(&conv.thread_id) {
                right_drawer::open_group_management(
                    state,
                    runtime,
                    &conv.thread_id,
                    GroupMgmtTab::Settings,
                );
            } else {
                select_thread(state, runtime, key.clone());
                state.right_drawer_open = true;
                runtime.send(UiCommand::RefreshGroupInfo(conv.thread_id.clone()));
            }
            ui.close();
        }
    }

    if !conv.is_cloud {
        ui.menu_button(
            format!(
                "{} ({})",
                tr(&lang, "Tin nhắn tự xóa"),
                tr(&lang, format_ttl_label(conv.auto_delete_ttl))
            ),
            |ui| {
                for &(ttl_ms, label) in TTL_OPTIONS {
                    let selected = conv.auto_delete_ttl == ttl_ms
                        || (ttl_ms == 0 && conv.auto_delete_ttl <= 0);
                    if label_menu_row(ui, pal, None, tr(&lang, label), selected).clicked() {
                        runtime.send(UiCommand::SetAutoDeleteTtl {
                            thread: key.clone(),
                            ttl_ms,
                        });
                        ui.close();
                    }
                }
            },
        );

        let hide_label = if conv.is_hidden {
            tr(&lang, "Hiện trò chuyện")
        } else {
            tr(&lang, "Ẩn trò chuyện")
        };
        if ui.button(hide_label).clicked() {
            if !conv.is_hidden && state.hidden_pin_md5.is_none() {
                state.modal = ModalKind::HiddenPinSetup {
                    target_thread: Some(key.clone()),
                    pin_input: String::new(),
                    confirm_pin: String::new(),
                    is_reset: false,
                };
            } else {
                runtime.send(UiCommand::SetConversationHidden {
                    thread: key.clone(),
                    hidden: !conv.is_hidden,
                });
            }
            ui.close();
        }

        if conv.is_archived || state.settings.archived_chat_status {
            let archive_label = if conv.is_archived {
                tr(&lang, "Chuyển về Ưu tiên")
            } else {
                tr(&lang, "Chuyển sang Khác")
            };
            if ui.button(archive_label).clicked() {
                runtime.send(UiCommand::SetConversationArchived {
                    thread: key.clone(),
                    archived: !conv.is_archived,
                });
                ui.close();
            }
        }

        let is_share_blocked = state.block_sharing_threads.contains(&conv.thread_id)
            || conv
                .thread_id
                .strip_prefix('g')
                .is_some_and(|stripped| state.block_sharing_threads.contains(stripped));
        let share_label = if is_share_blocked {
            tr(&lang, "Bỏ chặn chia sẻ")
        } else {
            tr(&lang, "Chặn chia sẻ")
        };
        if ui.button(share_label).clicked() {
            runtime.send(UiCommand::SetBlockSharing {
                thread: key.clone(),
                blocked: !is_share_blocked,
            });
            ui.close();
        }

        if ui.button(tr(&lang, "Tạo nhắc hẹn")).clicked() {
            let default_dt = Local::now() + Duration::hours(1);
            state.modal = ModalKind::CreateBoardItem {
                thread: key.clone(),
                is_reminder: true,
                title: String::new(),
                hours_from_now: 1,
                repeat: 0,
                pin: false,
                edit_topic_id: None,
                date_str: default_dt.format("%d/%m/%Y").to_string(),
                time_str: default_dt.format("%H:%M").to_string(),
            };
            ui.close();
        }
    }

    if ui.button(tr(&lang, "Xuất lịch sử trò chuyện")).clicked() {
        runtime.send(UiCommand::ExportThreadMessagesJson {
            thread: key.clone(),
        });
        ui.close();
    }

    if !conv.is_cloud {
        ui.separator();

        if conv.thread_type == thread_type::USER {
            let is_blocked = state
                .users
                .get(&conv.thread_id)
                .is_some_and(|u| u.is_blocked)
                || state.blocked_users.iter().any(|u| u.uid == conv.thread_id);
            let block_label = if is_blocked {
                tr(&lang, "Bỏ chặn người này")
            } else {
                tr(&lang, "Chặn người này")
            };
            if ui
                .button(RichText::new(block_label).color(if is_blocked {
                    pal.accent_blue
                } else {
                    pal.danger_red
                }))
                .clicked()
            {
                if is_blocked {
                    runtime.send(UiCommand::UnblockUser(conv.thread_id.clone()));
                } else {
                    let name = state.user_display_label(&conv.thread_id, &conv.title);
                    state.modal = ModalKind::Confirm(ConfirmAction::BlockUser {
                        uid: conv.thread_id.clone(),
                        name,
                    });
                }
                ui.close();
            }
        } else if conv.thread_type == thread_type::GROUP {
            let owner_must_transfer = state.groups.get(&conv.thread_id).is_some_and(|g| {
                let is_owner = !state.self_uid.is_empty() && g.creator_id == state.self_uid;
                let member_count = g
                    .total_member
                    .max(g.member_ids.len() as i32)
                    .max(g.members.len() as i32);
                is_owner && member_count > 1
            });
            if ui
                .button(RichText::new(tr(&lang, "Rời nhóm")).color(pal.danger_red))
                .clicked()
            {
                if owner_must_transfer {
                    state.show_toast(
                        tr(
                            &lang,
                            "Bạn đang là trưởng nhóm. Vui lòng chuyển quyền trưởng nhóm trước khi rời nhóm.",
                        ),
                        true,
                    );
                    right_drawer::open_group_management(
                        state,
                        runtime,
                        &conv.thread_id,
                        GroupMgmtTab::Members,
                    );
                } else {
                    state.modal = ModalKind::Confirm(ConfirmAction::LeaveGroup {
                        group_id: conv.thread_id.clone(),
                        silent: false,
                    });
                }
                ui.close();
            }
        }

        if ui.button(tr(&lang, "Xóa lịch sử trò chuyện")).clicked() {
            state.modal = ModalKind::Confirm(ConfirmAction::ClearHistory(key.clone()));
            ui.close();
        }

        if ui
            .button(RichText::new(tr(&lang, "Xóa hội thoại")).color(pal.danger_red))
            .clicked()
        {
            state.modal = ModalKind::Confirm(ConfirmAction::DeleteConversation(key.clone()));
            ui.close();
        }
    }
}

fn select_thread(state: &mut AppState, runtime: &RuntimeHandle, key: ThreadKey) {
    state.selected_thread = Some(key.clone());
    state.clear_transient_chat_state();
    state.in_chat_search_query.clear();
    state.in_chat_search_results.clear();
    state.nav_tab = NavTab::Messages;
    runtime.send(UiCommand::SelectConversation(key));
}

struct ResolvedThreadDisplay {
    title: String,
    avatar: String,
    is_cloud: bool,
    collage_tiles: Option<Vec<(Option<egui::TextureHandle>, String)>>,
}

fn resolve_thread_display(state: &AppState, key: &ThreadKey) -> ResolvedThreadDisplay {
    let lang = state.settings.ui_language.as_str();
    if let Some(c) = state
        .conversations
        .iter()
        .find(|c| c.thread_id == key.thread_id && c.thread_type == key.db_type())
    {
        let title = if c.is_cloud {
            tr(lang, "Cloud của tôi").to_string()
        } else if key.thread_type == ThreadType::User {
            state.user_display_label(&c.thread_id, &c.title)
        } else if !c.title.is_empty() {
            c.title.clone()
        } else {
            c.thread_id.clone()
        };
        let tiles = if key.thread_type == ThreadType::Group && c.avatar.trim().is_empty() {
            Some(state.group_member_tiles(&c.thread_id))
        } else {
            None
        };
        return ResolvedThreadDisplay {
            title,
            avatar: c.avatar.clone(),
            is_cloud: c.is_cloud,
            collage_tiles: tiles,
        };
    }

    match key.thread_type {
        ThreadType::Group => {
            if let Some(g) = state.groups.get(&key.thread_id) {
                let title = if g.name.is_empty() {
                    format!("{} {}", tr(lang, "Nhóm"), g.group_id)
                } else {
                    g.name.clone()
                };
                let tiles = if g.avatar.trim().is_empty() {
                    Some(state.group_member_tiles(&g.group_id))
                } else {
                    None
                };
                ResolvedThreadDisplay {
                    title,
                    avatar: g.avatar.clone(),
                    is_cloud: false,
                    collage_tiles: tiles,
                }
            } else {
                ResolvedThreadDisplay {
                    title: key.thread_id.clone(),
                    avatar: String::new(),
                    is_cloud: false,
                    collage_tiles: None,
                }
            }
        }
        ThreadType::User => {
            if !state.send2me_id.is_empty() && key.thread_id == state.send2me_id {
                return ResolvedThreadDisplay {
                    title: tr(lang, "Cloud của tôi").to_string(),
                    avatar: String::new(),
                    is_cloud: true,
                    collage_tiles: None,
                };
            }
            let title = state.resolve_sender_name(&key.thread_id, "");
            let avt = state
                .resolve_avatar_url(&key.thread_id)
                .unwrap_or("")
                .to_string();
            ResolvedThreadDisplay {
                title,
                avatar: avt,
                is_cloud: false,
                collage_tiles: None,
            }
        }
    }
}

pub(crate) fn label_display_text(lbl: &ConversationLabel) -> String {
    let base = if !lbl.text.trim().is_empty() {
        lbl.text.trim()
    } else if !lbl.text_key.trim().is_empty() {
        lbl.text_key.trim()
    } else {
        lbl.id.as_str()
    };
    let emoji = lbl.emoji.trim();
    if emoji.is_empty() {
        base.to_string()
    } else {
        format!("{emoji} {base}")
    }
}

pub(crate) fn parse_hex_color(raw: &str, fallback: Color32) -> Color32 {
    let hex = raw.trim().trim_start_matches('#');
    let bytes = hex.as_bytes();
    match bytes.len() {
        3 => {
            let (Some(r), Some(g), Some(b)) = (
                hex_nibble(bytes[0]),
                hex_nibble(bytes[1]),
                hex_nibble(bytes[2]),
            ) else {
                return fallback;
            };
            Color32::from_rgb(r * 17, g * 17, b * 17)
        }
        6 => {
            let (Ok(r), Ok(g), Ok(b)) = (
                u8::from_str_radix(&hex[0..2], 16),
                u8::from_str_radix(&hex[2..4], 16),
                u8::from_str_radix(&hex[4..6], 16),
            ) else {
                return fallback;
            };
            Color32::from_rgb(r, g, b)
        }
        8 => {
            let (Ok(r), Ok(g), Ok(b), Ok(a)) = (
                u8::from_str_radix(&hex[0..2], 16),
                u8::from_str_radix(&hex[2..4], 16),
                u8::from_str_radix(&hex[4..6], 16),
                u8::from_str_radix(&hex[6..8], 16),
            ) else {
                return fallback;
            };
            Color32::from_rgba_unmultiplied(r, g, b, a)
        }
        _ => fallback,
    }
}

fn hex_nibble(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::theme::ThemeMode;

    #[test]
    fn conv_filters_isolate_hidden_and_align_unread() {
        let mut state = AppState::new(ThemeMode::Light);
        state.self_uid = "me".into();
        state.hidden_pin_md5 = Some("deadbeef".into());
        state.users.insert(
            "friend1".into(),
            DbUser {
                uid: "friend1".into(),
                is_friend: true,
                ..Default::default()
            },
        );
        state.conversations = vec![
            DbConversation {
                thread_id: "friend1".into(),
                thread_type: thread_type::USER,
                unread_count: 2,
                is_archived: false,
                is_hidden: false,
                ..Default::default()
            },
            DbConversation {
                thread_id: "archived_stranger".into(),
                thread_type: thread_type::USER,
                unread_count: 3,
                is_archived: true,
                is_hidden: false,
                ..Default::default()
            },
            DbConversation {
                thread_id: "hidden_archived".into(),
                thread_type: thread_type::GROUP,
                unread_count: 5,
                is_archived: true,
                is_hidden: true,
                ..Default::default()
            },
            DbConversation {
                thread_id: "stranger1".into(),
                thread_type: thread_type::USER,
                unread_count: 1,
                is_archived: false,
                is_hidden: false,
                ..Default::default()
            },
        ];

        assert!(conv_matches_filter(&state, &state.conversations[0], ConvFilter::Priority, true));
        assert!(!conv_matches_filter(&state, &state.conversations[1], ConvFilter::Priority, true));
        assert!(!conv_matches_filter(&state, &state.conversations[2], ConvFilter::Priority, true));
        assert!(conv_matches_filter(&state, &state.conversations[1], ConvFilter::Other, true));
        assert!(!conv_matches_filter(&state, &state.conversations[2], ConvFilter::Other, true));

        assert!(!conv_matches_filter(&state, &state.conversations[2], ConvFilter::Hidden, false));
        assert!(conv_matches_filter(&state, &state.conversations[2], ConvFilter::Hidden, true));

        assert_eq!(conv_filter_unread_count(&state, ConvFilter::Unread, false), 3);
        assert_eq!(conv_filter_unread_count(&state, ConvFilter::Unread, true), 3);
        assert_eq!(conv_filter_unread_count(&state, ConvFilter::Unread, false), state.unread_badge_count());
        assert_eq!(conv_filter_unread_count(&state, ConvFilter::Other, true), 3);
        assert_eq!(conv_filter_unread_count(&state, ConvFilter::Strangers, false), 1);
        assert_eq!(conv_filter_unread_count(&state, ConvFilter::Hidden, false), 0);
        assert_eq!(conv_filter_unread_count(&state, ConvFilter::Hidden, true), 5);

        state.settings.archived_chat_status = false;
        assert!(conv_matches_filter(&state, &state.conversations[1], ConvFilter::Priority, false));
        assert!(conv_matches_filter(&state, &state.conversations[1], ConvFilter::Strangers, false));
        assert!(!conv_matches_filter(&state, &state.conversations[1], ConvFilter::Other, true));
        assert_eq!(conv_filter_unread_count(&state, ConvFilter::Unread, false), 6);
        assert_eq!(conv_filter_unread_count(&state, ConvFilter::Unread, true), 11);
        assert_eq!(conv_filter_unread_count(&state, ConvFilter::Unread, false), state.unread_badge_count());
    }

    #[test]
    fn sidebar_pin_search_guard_blocks_pin_prefixes_and_exact_pin_only() {
        assert!(!should_dispatch_sidebar_global_search(true, false, "1"));
        assert!(!should_dispatch_sidebar_global_search(true, false, "12"));
        assert!(!should_dispatch_sidebar_global_search(true, false, "123"));
        assert!(!should_dispatch_sidebar_global_search(true, true, "1234"));
        assert!(should_dispatch_sidebar_global_search(true, false, "9999"));
        assert!(should_dispatch_sidebar_global_search(true, false, "0901234567"));
        assert!(should_dispatch_sidebar_global_search(true, false, "12a"));
        assert!(should_dispatch_sidebar_global_search(false, false, "12"));
    }

    #[test]
    fn sync_and_prune_selected_labels_removes_deleted_labels() {
        let mut state = AppState::new(ThemeMode::Light);
        state.labels = vec![ConversationLabel {
            id: "lbl_keep".into(),
            text: "Keep".into(),
            emoji: String::new(),
            color: "#0068FF".into(),
            ..Default::default()
        }];
        state.selected_label_ids = vec!["lbl_keep".into(), "lbl_deleted".into()];
        state.selected_label_filter = Some("lbl_deleted".into());

        let active = sync_and_prune_selected_labels(&mut state);
        assert_eq!(active.len(), 1);
        assert_eq!(active[0].id, "lbl_keep");
        assert_eq!(state.selected_label_ids, vec!["lbl_keep"]);
        assert_eq!(state.selected_label_filter.as_deref(), Some("lbl_keep"));

        state.labels.clear();
        let active_after_clear = sync_and_prune_selected_labels(&mut state);
        assert!(active_after_clear.is_empty());
        assert!(state.selected_label_ids.is_empty());
        assert!(state.selected_label_filter.is_none());
    }

    #[test]
    fn search_message_preview_is_never_blank_for_attachments() {
        let file_msg = DbMessage {
            msg_type: "share.file".into(),
            content_json: serde_json::json!({ "title": "hop_dong.pdf" }).to_string(),
            ..Default::default()
        };
        assert_eq!(format_search_message_preview(&file_msg, "vi"), "[Tệp] hop_dong.pdf");

        let link_msg = DbMessage {
            msg_type: "chat.link".into(),
            content_json: serde_json::json!({ "href": "https://zalo.me" }).to_string(),
            ..Default::default()
        };
        assert_eq!(
            format_search_message_preview(&link_msg, "vi"),
            "[Liên kết] https://zalo.me"
        );

        let loc_msg = DbMessage {
            msg_type: "chat.location.new".into(),
            content_json: serde_json::json!({ "params": r#"{"locationName":"Bến Thành"}"# }).to_string(),
            ..Default::default()
        };
        assert_eq!(format_search_message_preview(&loc_msg, "vi"), "[Vị trí] Bến Thành");

        let unknown_empty = DbMessage {
            msg_type: "custom.unknown".into(),
            ..Default::default()
        };
        assert!(!format_search_message_preview(&unknown_empty, "vi").trim().is_empty());
    }

    #[test]
    fn remote_lookup_query_classification_and_online_status_work() {
        assert_eq!(
            classify_remote_user_query("0901234567"),
            Some(RemoteLookupKind::Phone { auto_queried: true })
        );
        assert_eq!(
            classify_remote_user_query("+84901234567"),
            Some(RemoteLookupKind::Phone { auto_queried: true })
        );
        assert_eq!(
            classify_remote_user_query("12345678"),
            Some(RemoteLookupKind::Phone { auto_queried: false })
        );
        assert_eq!(classify_remote_user_query("@zalo_user"), Some(RemoteLookupKind::Username));
        assert_eq!(classify_remote_user_query("hello"), None);
        assert_eq!(
            normalize_phone_digits("+84 901 234 567"),
            normalize_phone_digits("0901234567")
        );

        let mut state = AppState::new(ThemeMode::Light);
        state.self_uid = "me".into();
        state.online_uids.insert("u1".into());
        state.user_online_status.insert("u2".into(), 1_700_000_000_000);
        state.user_online_status.insert("u3".into(), 1_700_000_000);
        state.user_online_status.insert("u4".into(), 1_699_000_000_000);

        let now_ms = 1_700_000_120_000;
        assert!(is_user_online_at(&state, "u1", now_ms));
        assert!(is_user_online_at(&state, "u2", now_ms));
        assert!(is_user_online_at(&state, "u3", now_ms));
        assert!(!is_user_online_at(&state, "u4", now_ms));
        assert!(!is_user_online_at(&state, "me", now_ms));

        assert_eq!(normalize_open_url("zalo.me"), Some("https://zalo.me".to_string()));
        assert_eq!(normalize_open_url("javascript:alert(1)"), None);
    }

    #[test]
    fn highlighted_text_job_matches_vietnamese_folded_spans_and_formats_sections() {
        let light = theme::LIGHT_PALETTE;
        let text = "Nguyễn Văn Đạt - Dự án";
        let ranges = find_folded_match_ranges(text, "van dat");
        assert_eq!(ranges.len(), 1);
        assert_eq!(&text[ranges[0].0..ranges[0].1], "Văn Đạt");

        let job = highlighted_text_job(
            text,
            "van dat",
            14.0,
            FontFamily::Name(FONT_SEMIBOLD.into()),
            light.text_primary,
            light.accent_blue,
        );
        assert_eq!(job.text, text);
        assert_eq!(job.sections.len(), 3);
        assert_eq!(job.sections[0].format.color, light.text_primary);
        assert_eq!(job.sections[1].format.color, light.accent_blue);
        assert_eq!(
            job.sections[1].format.font_id.family,
            FontFamily::Name(FONT_BOLD.into())
        );
        assert_eq!(job.sections[2].format.color, light.text_primary);

        let nfd_text = "Nguye\u{0302}\u{0303}n An";
        let nfd_ranges = find_folded_match_ranges(nfd_text, "nguyen");
        assert_eq!(nfd_ranges.len(), 1);
        assert_eq!(&nfd_text[nfd_ranges[0].0..nfd_ranges[0].1], "Nguye\u{0302}\u{0303}n");

        let empty_job = highlighted_text_job(
            text,
            "   ",
            14.0,
            FontFamily::Proportional,
            light.text_secondary,
            light.accent_blue,
        );
        assert_eq!(empty_job.sections.len(), 1);
        assert_eq!(empty_job.sections[0].format.color, light.text_secondary);
    }

    #[test]
    fn cached_label_ids_for_invalidates_when_labels_json_changes() {
        let mut state = AppState::new(ThemeMode::Light);
        let mut conv = DbConversation {
            thread_id: "u100".into(),
            thread_type: thread_type::USER,
            labels_json: r#"["vip","work"]"#.into(),
            ..Default::default()
        };
        assert_eq!(
            cached_label_ids_for(&mut state.conv_label_ids_cache, &conv),
            &["vip", "work"]
        );
        conv.labels_json = r#"["family"]"#.into();
        assert_eq!(
            cached_label_ids_for(&mut state.conv_label_ids_cache, &conv),
            &["family"]
        );
    }

    #[test]
    fn group_sender_resolution_and_numeric_uid_hiding_work() {
        assert!(looks_like_numeric_uid("7079056173155529609"));
        assert!(looks_like_numeric_uid("  1234567 "));
        assert!(!looks_like_numeric_uid("123456"));
        assert!(!looks_like_numeric_uid("Minh Anh"));
        assert!(!looks_like_numeric_uid("1234567a"));

        let mut state = AppState::new(ThemeMode::Dark);
        state.self_uid = "999999999".into();

        let unresolved_conv = DbConversation {
            thread_id: "grp_1".into(),
            thread_type: thread_type::GROUP,
            title: "Nhóm Thử".into(),
            last_msg_sender: "7079056173155529609".into(),
            last_msg_preview: "Hẹn gặp lúc 8h".into(),
            ..Default::default()
        };
        assert_eq!(resolve_conv_last_sender(&state, &unresolved_conv), "7079056173155529609");
        assert_eq!(format_conv_preview(&state, &unresolved_conv), "Hẹn gặp lúc 8h");

        state.groups.insert(
            "grp_1".into(),
            DbGroup {
                group_id: "grp_1".into(),
                name: "Nhóm Thử".into(),
                members: vec![zalo_store::DbGroupMember {
                    uid: "7079056173155529609".into(),
                    display_name: "Hoàng Nam".into(),
                    ..Default::default()
                }],
                ..Default::default()
            },
        );
        assert_eq!(resolve_conv_last_sender(&state, &unresolved_conv), "Hoàng Nam");
        assert_eq!(
            format_conv_preview(&state, &unresolved_conv),
            "Hoàng Nam: Hẹn gặp lúc 8h"
        );

        let msg_fallback_conv = DbConversation {
            thread_id: "grp_2".into(),
            thread_type: thread_type::GROUP,
            title: "Nhóm Hai".into(),
            last_msg_id: "missing_id".into(),
            last_msg_sender: "8888888888".into(),
            last_msg_preview: "Đã nhận tài liệu".into(),
            ..Default::default()
        };
        let tkey = AppState::thread_map_key("grp_2", ThreadType::Group);
        state.messages_by_thread.insert(
            tkey,
            vec![DbMessage {
                msg_id: "other_id".into(),
                thread_id: "grp_2".into(),
                thread_type: thread_type::GROUP,
                uid_from: "8888888888".into(),
                sender_name: "Lan Anh".into(),
                ..Default::default()
            }],
        );
        assert_eq!(resolve_conv_last_sender(&state, &msg_fallback_conv), "Lan Anh");
        assert_eq!(
            format_conv_preview(&state, &msg_fallback_conv),
            "Lan Anh: Đã nhận tài liệu"
        );
    }

    #[test]
    fn preview_helpers_filter_placeholders_and_format_ecard_and_recommended_calls() {
        let raw_json_arr = r#"[{"action":"recommened.call","params":"{}"}]"#;
        let call_msg = DbMessage {
            msg_type: "chat.recommended".into(),
            content_text: "sendBubbleMessage".into(),
            content_json: serde_json::json!({
                "action": "recommened.misscall",
                "params": r#"{"callType":0,"isCaller":0}"#
            })
            .to_string(),
            ..Default::default()
        };
        let call_preview = format_search_message_preview(&call_msg, "vi");
        assert!(!call_preview.contains("sendBubbleMessage"));
        assert!(!call_preview.trim().is_empty());

        let ecard_msg = DbMessage {
            msg_type: "chat.ecard".into(),
            content_text: "[Attachment]".into(),
            content_json: "{}".into(),
            ..Default::default()
        };
        assert_eq!(format_search_message_preview(&ecard_msg, "vi"), "[Thiệp]");

        let raw_arr_msg = DbMessage {
            msg_type: "custom.other".into(),
            content_text: raw_json_arr.into(),
            ..Default::default()
        };
        assert_eq!(format_search_message_preview(&raw_arr_msg, "vi"), "[Tin nhắn]");

        let mut state = AppState::new(ThemeMode::Light);
        let conv_no_msg = DbConversation {
            thread_id: "u_1".into(),
            thread_type: thread_type::USER,
            last_msg_preview: "sendBubbleMessage".into(),
            ..Default::default()
        };
        assert_eq!(format_conv_preview(&state, &conv_no_msg), "[Tin nhắn]");

        let conv_attachment = DbConversation {
            thread_id: "u_2".into(),
            thread_type: thread_type::USER,
            last_msg_id: "m_img".into(),
            last_msg_preview: "[Attachment]".into(),
            ..Default::default()
        };
        state.messages_by_thread.insert(
            AppState::thread_map_key("u_2", ThreadType::User),
            vec![DbMessage {
                msg_id: "m_img".into(),
                thread_id: "u_2".into(),
                thread_type: thread_type::USER,
                msg_type: "chat.photo".into(),
                ..Default::default()
            }],
        );
        assert_eq!(format_conv_preview(&state, &conv_attachment), "[Hình ảnh]");

        let conv_raw_arr = DbConversation {
            thread_id: "u_3".into(),
            thread_type: thread_type::USER,
            last_msg_preview: raw_json_arr.into(),
            ..Default::default()
        };
        assert_eq!(format_conv_preview(&state, &conv_raw_arr), "[Tin nhắn]");
    }
}
