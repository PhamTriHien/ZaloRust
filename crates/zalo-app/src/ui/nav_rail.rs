use std::collections::HashSet;

use egui::{
    Align2, Color32, CornerRadius, CursorIcon, FontFamily, FontId, Frame, Margin, Popup, Pos2,
    Rect, RichText, Sense, Stroke, StrokeKind, Vec2,
};
use zalo_proto::models::ThreadType;

use crate::i18n::tr;
use crate::runtime::RuntimeHandle;
use crate::state::{
    AppState, AuthPhase, ConfirmAction, ModalKind, NavTab, SettingsTab, ThreadKey,
    USER_MODE_AVAILABLE, USER_MODE_INVISIBLE, UiCommand, UserPresenceStatus, WsConnectionStatus,
    presence_dot_color,
};
use crate::theme::{self, FONT_BOLD, ThemeMode, ZaloPalette};
use crate::ui::avatar;
use crate::ui::icons::{self, IconKind};
use crate::ui::motion;

fn cloud_thread_id(state: &AppState) -> Option<String> {
    if !state.send2me_id.trim().is_empty() {
        Some(state.send2me_id.clone())
    } else if !state.self_uid.trim().is_empty() {
        Some(state.self_uid.clone())
    } else {
        None
    }
}

fn is_cloud_thread(state: &AppState, key: &ThreadKey) -> bool {
    if key.thread_type != ThreadType::User {
        return false;
    }
    state
        .conversations
        .iter()
        .any(|c| c.is_cloud && c.thread_id == key.thread_id && c.thread_type == key.db_type())
        || cloud_thread_id(state).is_some_and(|cid| cid == key.thread_id)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct WsIndicatorSpec {
    color: Color32,
    tooltip: &'static str,
    can_reconnect: bool,
    is_connecting: bool,
}

fn ws_indicator_spec(
    auth_phase: &AuthPhase,
    ws_status: WsConnectionStatus,
    pal: &ZaloPalette,
) -> Option<WsIndicatorSpec> {
    if *auth_phase != AuthPhase::Authenticated {
        return None;
    }
    match ws_status {
        WsConnectionStatus::Connected => None,
        WsConnectionStatus::Connecting => Some(WsIndicatorSpec {
            color: pal.pin_amber,
            tooltip: "Đang kết nối lại...",
            can_reconnect: false,
            is_connecting: true,
        }),
        WsConnectionStatus::DuplicateConnection => Some(WsIndicatorSpec {
            color: pal.danger_red,
            tooltip: "Đăng nhập ở nơi khác — Bấm để kết nối lại",
            can_reconnect: true,
            is_connecting: false,
        }),
        WsConnectionStatus::Disconnected => Some(WsIndicatorSpec {
            color: pal.danger_red,
            tooltip: "Mất kết nối — Bấm để kết nối lại",
            can_reconnect: true,
            is_connecting: false,
        }),
    }
}

fn resolve_self_nav_profile(state: &AppState, lang: &str) -> (String, String) {
    let db_me = (!state.self_uid.is_empty())
        .then(|| state.users.get(&state.self_uid))
        .flatten();
    let avatar = state
        .self_user
        .as_ref()
        .map(|u| u.avatar.trim())
        .filter(|s| !s.is_empty())
        .or_else(|| db_me.map(|u| u.avatar.trim()).filter(|s| !s.is_empty()))
        .unwrap_or("")
        .to_string();
    let name = state
        .self_user
        .as_ref()
        .and_then(|u| {
            [u.display_name.trim(), u.zalo_name.trim(), u.username.trim()]
                .into_iter()
                .find(|s| !s.is_empty())
        })
        .or_else(|| {
            db_me.and_then(|u| {
                [u.display_name.trim(), u.zalo_name.trim(), u.username.trim()]
                    .into_iter()
                    .find(|s| !s.is_empty())
            })
        })
        .map(str::to_string)
        .unwrap_or_else(|| {
            if state.self_user.is_some() || db_me.is_some() {
                tr(lang, "Tài khoản").to_string()
            } else {
                "Zalo".to_string()
            }
        });
    (avatar, name)
}

fn resolve_self_nav_user_mode(state: &AppState) -> i32 {
    let db_me = (!state.self_uid.is_empty())
        .then(|| state.users.get(&state.self_uid))
        .flatten();
    state
        .self_user
        .as_ref()
        .map(|u| u.user_mode)
        .or_else(|| db_me.map(|u| u.user_mode))
        .unwrap_or(USER_MODE_AVAILABLE)
}

fn should_show_self_online_dot(state: &AppState) -> bool {
    matches!(state.ws_status, WsConnectionStatus::Connected)
        && resolve_self_nav_user_mode(state) != USER_MODE_INVISIBLE
        && !(state.account_settings_loaded && state.account_settings.show_online_status == 0)
}

fn self_online_dot_color(state: &AppState, pal: &ZaloPalette) -> Option<Color32> {
    if !should_show_self_online_dot(state) {
        return None;
    }
    presence_dot_color(
        &UserPresenceStatus::Online {
            on_pc: true,
            on_web: false,
            user_mode: resolve_self_nav_user_mode(state),
        },
        pal,
    )
}

fn draw_self_account_menu(
    ui: &mut egui::Ui,
    state: &mut AppState,
    runtime: &RuntimeHandle,
    pal: &ZaloPalette,
    self_name: &str,
    include_quick_tools: bool,
) {
    let lang_owned = state.settings.ui_language.clone();
    let lang = lang_owned.as_str();
    ui.style_mut().wrap_mode = Some(egui::TextWrapMode::Extend);
    ui.set_min_width(180.0);
    ui.label(theme::semibold(self_name, 14.0, pal.text_primary));
    ui.separator();
    if ui.button(tr(lang, "Hồ sơ của bạn")).clicked() {
        state.clear_profile_return();
        state.modal = ModalKind::ProfileAndLogout;
        ui.close();
    }
    if ui.button(tr(lang, "Cài đặt")).clicked() {
        state.clear_profile_return();
        state.modal = ModalKind::Settings {
            tab: SettingsTab::General,
        };
        ui.close();
    }
    if include_quick_tools {
        ui.separator();
        draw_nav_quick_tools_menu(ui, state, runtime);
    } else if ui.button(tr(lang, "Chuyển tài khoản")).clicked() {
        state.clear_profile_return();
        runtime.send(UiCommand::RefreshSavedAccounts);
        state.modal = ModalKind::AccountSwitcher;
        ui.close();
    }
    ui.separator();
    if ui
        .button(RichText::new(tr(lang, "Đăng xuất")).color(pal.danger_red))
        .clicked()
    {
        state.clear_profile_return();
        state.modal = ModalKind::Confirm(ConfirmAction::Logout);
        ui.close();
    }
}

pub fn draw(ui: &mut egui::Ui, state: &mut AppState, runtime: &RuntimeHandle) {
    let pal = theme::resolve_palette(
        state.theme,
        state.settings.accent_preset,
        state.settings.high_contrast_override,
    );

    egui::Panel::left("nav_rail")
        .resizable(false)
        .exact_size(64.0)
        .show_separator_line(false)
        .frame(
            Frame::new()
                .fill(pal.nav_rail_bg)
                .inner_margin(Margin::symmetric(10, 14)),
        )
        .show(ui, |ui| {
            ui.vertical_centered(|ui| {
                let dark = theme::resolve_dark_mode(state.theme);
                let lang_owned = state.settings.ui_language.clone();
                let lang = lang_owned.as_str();
                let (self_avatar, self_name) = resolve_self_nav_profile(state, lang);
                let dot_color = self_online_dot_color(state, &pal);

                let av_resp = avatar::draw_avatar_with_status(
                    ui,
                    state,
                    runtime,
                    &pal,
                    &self_avatar,
                    &self_name,
                    44.0,
                    dot_color,
                    false,
                    pal.nav_rail_bg,
                    Some(Stroke::new(1.5, Color32::from_white_alpha(190))),
                );
                if ui.is_rect_visible(av_resp.rect) {
                    let av_hov = motion::hover_t(ui.ctx(), av_resp.id, av_resp.hovered());
                    let av_prs = motion::press_t(
                        ui.ctx(),
                        av_resp.id,
                        av_resp.is_pointer_button_down_on(),
                    );
                    if av_hov > 0.005 {
                        ui.painter().circle_filled(
                            av_resp.rect.center(),
                            22.0,
                            Color32::WHITE.gamma_multiply(av_hov * 0.08),
                        );
                    }
                    if av_prs > 0.005 {
                        ui.painter().circle(
                            av_resp.rect.center(),
                            22.0 * (1.0 - av_prs * 0.04),
                            Color32::WHITE.gamma_multiply(av_prs * 0.14),
                            Stroke::new(1.5, Color32::WHITE.gamma_multiply(av_prs * 0.45)),
                        );
                    }
                    motion::paint_click_ripple(ui, &av_resp, av_resp.rect, 22.0, Color32::WHITE);
                }
                av_resp.widget_info(|| {
                    egui::WidgetInfo::labeled(egui::Role::Button, true, &self_name)
                });
                let av_resp = av_resp
                    .on_hover_cursor(CursorIcon::PointingHand)
                    .on_hover_text(&self_name);

                let self_menu_id = ui.make_persistent_id("nav_self_account_popup");
                Popup::menu(&av_resp)
                    .id(self_menu_id)
                    .frame(
                        Frame::menu(ui.style())
                            .fill(pal.card_bg)
                            .stroke(Stroke::new(1.0, pal.border))
                            .shadow(theme::popover_shadow(dark)),
                    )
                    .width(224.0)
                    .show(|ui| {
                        draw_self_account_menu(ui, state, runtime, &pal, &self_name, false);
                    });
                av_resp.context_menu(|ui| {
                    draw_self_account_menu(ui, state, runtime, &pal, &self_name, true);
                });

                ui.add_space(16.0);

                let lang_owned = state.settings.ui_language.clone();
                let lang = lang_owned.as_str();
                let msg_resp = icons::icon_button(
                    ui,
                    Vec2::splat(44.0),
                    22.0,
                    IconKind::Chat,
                    Color32::WHITE,
                    Color32::TRANSPARENT,
                    pal.nav_rail_hover,
                    pal.nav_rail_active,
                    state.nav_tab == NavTab::Messages,
                    10.0,
                    tr(lang, "Tin nhắn (Ctrl+1)"),
                );
                msg_resp.widget_info(|| {
                    egui::WidgetInfo::labeled(egui::Role::Button, true, tr(lang, "Tin nhắn"))
                });
                let total_unread = state.unread_badge_count();
                if total_unread > 0 {
                    avatar::draw_badge_count(
                        ui,
                        Pos2::new(msg_resp.rect.right(), msg_resp.rect.top() + 8.0),
                        total_unread,
                        pal.unread_badge_bg,
                    );
                }
                if msg_resp.clicked() {
                    state.nav_tab = NavTab::Messages;
                    if let Some(prev) = state.previous_messages_thread.take() {
                        let is_currently_cloud = state
                            .selected_thread
                            .as_ref()
                            .is_some_and(|t| is_cloud_thread(state, t));
                        if is_currently_cloud || state.selected_thread.is_none() {
                            state.clear_transient_chat_state();
                            state.in_chat_search_query.clear();
                            state.in_chat_search_results.clear();
                            state.selected_thread = Some(prev.clone());
                            state.scroll_to_selected_conv = true;
                            runtime.send(UiCommand::SelectConversation(prev));
                        }
                    }
                }

                ui.add_space(6.0);

                let lang_owned = state.settings.ui_language.clone();
                let lang = lang_owned.as_str();
                let contacts_resp = icons::icon_button(
                    ui,
                    Vec2::splat(44.0),
                    22.0,
                    IconKind::Contacts,
                    Color32::WHITE,
                    Color32::TRANSPARENT,
                    pal.nav_rail_hover,
                    pal.nav_rail_active,
                    state.nav_tab == NavTab::Contacts,
                    10.0,
                    tr(lang, "Danh bạ (Ctrl+2)"),
                );
                contacts_resp.widget_info(|| {
                    egui::WidgetInfo::labeled(egui::Role::Button, true, tr(lang, "Danh bạ"))
                });
                let contacts_badge = contacts_badge_count(state);
                if contacts_badge > 0 {
                    avatar::draw_badge_count(
                        ui,
                        Pos2::new(contacts_resp.rect.right(), contacts_resp.rect.top() + 8.0),
                        contacts_badge,
                        pal.unread_badge_bg,
                    );
                }
                if contacts_resp.clicked() {
                    state.nav_tab = NavTab::Contacts;
                }

                ui.add_space(6.0);

                let todo_resp = icons::icon_button(
                    ui,
                    Vec2::splat(44.0),
                    22.0,
                    IconKind::Todo,
                    Color32::WHITE,
                    Color32::TRANSPARENT,
                    pal.nav_rail_hover,
                    pal.nav_rail_active,
                    state.nav_tab == NavTab::Todo,
                    10.0,
                    tr(lang, "Giao việc (Ctrl+3)"),
                );
                todo_resp.widget_info(|| {
                    egui::WidgetInfo::labeled(egui::Role::Button, true, tr(lang, "Công việc"))
                });
                let pending_todos = state.todos.iter().filter(|t| t.status == 0).count() as i32;
                if pending_todos > 0 {
                    avatar::draw_badge_count(
                        ui,
                        Pos2::new(todo_resp.rect.right(), todo_resp.rect.top() + 8.0),
                        pending_todos,
                        pal.unread_badge_bg,
                    );
                }
                if todo_resp.clicked() {
                    state.nav_tab = NavTab::Todo;
                    state.todos_loading = true;
                    runtime.send(UiCommand::LoadTodos(state.todo_filter));
                }

                ui.add_space(6.0);

                let cloud_resp = icons::icon_button(
                    ui,
                    Vec2::splat(44.0),
                    22.0,
                    IconKind::Cloud,
                    Color32::WHITE,
                    Color32::TRANSPARENT,
                    pal.nav_rail_hover,
                    pal.nav_rail_active,
                    state.nav_tab == NavTab::Cloud,
                    10.0,
                    tr(lang, "Cloud của tôi (Ctrl+4)"),
                );
                cloud_resp.widget_info(|| {
                    egui::WidgetInfo::labeled(egui::Role::Button, true, tr(lang, "Cloud"))
                });
                if cloud_resp.clicked() {
                    if state.nav_tab != NavTab::Cloud
                        && let Some(cur) = state.selected_thread.as_ref()
                        && !is_cloud_thread(state, cur)
                    {
                        state.previous_messages_thread = Some(cur.clone());
                    }
                    state.nav_tab = NavTab::Cloud;
                    if let Some(cid) = cloud_thread_id(state) {
                        let key = ThreadKey::user(cid);
                        state.selected_thread = Some(key.clone());
                        state.clear_transient_chat_state();
                        state.in_chat_search_query.clear();
                        state.in_chat_search_results.clear();
                        runtime.send(UiCommand::SelectConversation(key));
                    }
                }

                let active_rect = match state.nav_tab {
                    NavTab::Messages => msg_resp.rect,
                    NavTab::Contacts => contacts_resp.rect,
                    NavTab::Todo => todo_resp.rect,
                    NavTab::Cloud => cloud_resp.rect,
                };
                let pill_y = motion::slide_f32(
                    ui.ctx(),
                    egui::Id::unique("nav_rail_active_y"),
                    active_rect.center().y,
                    motion::DUR_TAB_SLIDE,
                );
                let pill_rect = Rect::from_center_size(
                    Pos2::new(active_rect.left() - 6.5, pill_y),
                    Vec2::new(3.0, 22.0),
                );
                if ui.is_rect_visible(pill_rect) {
                    let pill_color = if dark { pal.accent_blue } else { Color32::WHITE };
                    ui.painter()
                        .rect_filled(pill_rect, CornerRadius::same(2), pill_color);
                }

                ui.add_space(6.0);

                let dark = theme::resolve_dark_mode(state.theme);
                let tools_popup_id = ui.make_persistent_id("nav_quick_tools_popup");
                let tools_open = Popup::is_id_open(ui.ctx(), tools_popup_id);
                let tools_resp = icons::icon_button(
                    ui,
                    Vec2::splat(44.0),
                    22.0,
                    IconKind::Board,
                    Color32::WHITE,
                    Color32::TRANSPARENT,
                    pal.nav_rail_hover,
                    pal.nav_rail_active,
                    tools_open,
                    10.0,
                    tr(lang, "Công cụ"),
                );
                tools_resp.widget_info(|| {
                    egui::WidgetInfo::labeled(egui::Role::Button, true, tr(lang, "Công cụ"))
                });
                Popup::menu(&tools_resp)
                    .id(tools_popup_id)
                    .frame(
                        Frame::menu(ui.style())
                            .fill(pal.card_bg)
                            .stroke(Stroke::new(1.0, pal.border))
                            .shadow(theme::popover_shadow(dark)),
                    )
                    .width(216.0)
                    .show(|ui| {
                        draw_nav_quick_tools_menu(ui, state, runtime);
                    });

                ui.with_layout(egui::Layout::bottom_up(egui::Align::Center), |ui| {
                    let lang_owned = state.settings.ui_language.clone();
                    let lang = lang_owned.as_str();
                    let update_ver_badge = state
                        .client_update_info
                        .as_ref()
                        .filter(|u| u.has_update)
                        .map(|u| {
                            if !u.update_version_text.trim().is_empty() {
                                u.update_version_text.trim().to_string()
                            } else {
                                u.update_version.trim().to_string()
                            }
                        });
                    let settings_tip = match update_ver_badge.as_deref() {
                        Some(v) if !v.is_empty() => format!(
                            "{} · {} ({v})",
                            tr(lang, "Cài đặt"),
                            tr(lang, "Có phiên bản mới")
                        ),
                        Some(_) => format!(
                            "{} · {}",
                            tr(lang, "Cài đặt"),
                            tr(lang, "Có phiên bản mới")
                        ),
                        None => tr(lang, "Cài đặt").to_string(),
                    };
                    let settings_btn = icons::icon_button(
                        ui,
                        Vec2::splat(44.0),
                        22.0,
                        IconKind::Settings,
                        Color32::WHITE,
                        Color32::TRANSPARENT,
                        pal.nav_rail_hover,
                        pal.nav_rail_active,
                        matches!(state.modal, ModalKind::Settings { .. }),
                        10.0,
                        &settings_tip,
                    );
                    if update_ver_badge.is_some() && ui.is_rect_visible(settings_btn.rect) {
                        let dot_c = egui::pos2(
                            settings_btn.rect.right() - 8.5,
                            settings_btn.rect.top() + 8.5,
                        );
                        ui.painter().circle(
                            dot_c,
                            4.5,
                            Color32::from_rgb(245, 158, 11),
                            Stroke::new(1.5, pal.nav_rail_bg),
                        );
                    }
                    settings_btn.widget_info(|| {
                        egui::WidgetInfo::labeled(egui::Role::Button, true, settings_tip.clone())
                    });
                    if settings_btn.clicked() {
                        let target_tab = if update_ver_badge.is_some()
                            && state.update_banner_dismissed
                        {
                            SettingsTab::Account
                        } else {
                            SettingsTab::General
                        };
                        state.modal = ModalKind::Settings { tab: target_tab };
                    }
                    settings_btn.context_menu(|ui| {
                        if ui
                            .button(tr(&state.settings.ui_language, "Cài đặt chung"))
                            .clicked()
                        {
                            state.modal = ModalKind::Settings {
                                tab: SettingsTab::General,
                            };
                            ui.close();
                        }
                        ui.separator();
                        draw_nav_quick_tools_menu(ui, state, runtime);
                    });

                    ui.add_space(6.0);

                    let is_dark = theme::resolve_dark_mode(state.theme);
                    let (theme_icon, next_mode, theme_tip_key) = match (state.theme, is_dark) {
                        (ThemeMode::System, true) => (
                            IconKind::Sun,
                            ThemeMode::Light,
                            "Giao diện hệ thống (Tối) — Chuyển sang Sáng",
                        ),
                        (ThemeMode::System, false) => (
                            IconKind::Moon,
                            ThemeMode::Dark,
                            "Giao diện hệ thống (Sáng) — Chuyển sang Tối",
                        ),
                        (ThemeMode::GlassDark, _) => (
                            IconKind::Sun,
                            ThemeMode::GlassLight,
                            "Chuyển sang giao diện Kính sáng",
                        ),
                        (ThemeMode::GlassLight, _) => (
                            IconKind::Moon,
                            ThemeMode::GlassDark,
                            "Chuyển sang giao diện Kính tối",
                        ),
                        (_, true) => (IconKind::Sun, ThemeMode::Light, "Chuyển sang giao diện Sáng"),
                        (_, false) => (IconKind::Moon, ThemeMode::Dark, "Chuyển sang giao diện Tối"),
                    };
                    let lang_owned = state.settings.ui_language.clone();
                let lang = lang_owned.as_str();
                    let theme_resp = icons::icon_button(
                        ui,
                        Vec2::splat(44.0),
                        22.0,
                        theme_icon,
                        Color32::WHITE,
                        Color32::TRANSPARENT,
                        pal.nav_rail_hover,
                        pal.nav_rail_active,
                        false,
                        10.0,
                        tr(lang, theme_tip_key),
                    );
                    theme_resp.widget_info(|| {
                        egui::WidgetInfo::labeled(egui::Role::Button, true, tr(lang, "Giao diện"))
                    });
                    if theme_resp.clicked() {
                        state.theme = next_mode;
                        state.settings.theme = next_mode;
                        theme::apply_theme_full(
                            ui.ctx(),
                            next_mode,
                            state.settings.font_scale,
                            state.settings.accent_preset,
                            state.settings.high_contrast_override,
                        );
                        runtime.send(UiCommand::SetTheme(next_mode));
                    }

                    if let Some(spec) =
                        ws_indicator_spec(&state.auth_phase, state.ws_status, &pal)
                    {
                        ui.add_space(8.0);
                        let sense = if spec.can_reconnect {
                            Sense::click()
                        } else {
                            Sense::hover()
                        };
                        let (ind_rect, mut ind_resp) =
                            ui.allocate_exact_size(Vec2::splat(26.0), sense);
                        if ui.is_rect_visible(ind_rect) {
                            if spec.can_reconnect {
                                let hov = motion::hover_t(ui.ctx(), ind_resp.id, ind_resp.hovered());
                                if hov > 0.005 {
                                    ui.painter().circle_filled(
                                        ind_rect.center(),
                                        13.0,
                                        pal.nav_rail_hover.gamma_multiply(hov),
                                    );
                                }
                            }
                            if spec.is_connecting {
                                ui.painter().circle(
                                    ind_rect.center(),
                                    10.5,
                                    pal.pin_banner_bg,
                                    Stroke::new(1.2, spec.color),
                                );
                                let spinner_rect =
                                    Rect::from_center_size(ind_rect.center(), Vec2::splat(13.0));
                                ui.put(
                                    spinner_rect,
                                    egui::Spinner::new().size(13.0).color(spec.color),
                                );
                            } else {
                                let prs = if spec.can_reconnect {
                                    motion::press_t(
                                        ui.ctx(),
                                        ind_resp.id,
                                        ind_resp.is_pointer_button_down_on(),
                                    )
                                } else {
                                    0.0
                                };
                                let circle_r = 10.5 * (1.0 - prs * 0.08);
                                ui.painter().circle(
                                    ind_rect.center(),
                                    circle_r,
                                    pal.danger_banner_bg,
                                    Stroke::new(1.4, spec.color),
                                );
                                ui.painter().text(
                                    ind_rect.center(),
                                    Align2::CENTER_CENTER,
                                    "!",
                                    FontId::new(
                                        theme::scaled_size(12.5 * (1.0 - prs * 0.06)),
                                        FontFamily::Name(FONT_BOLD.into()),
                                    ),
                                    spec.color,
                                );
                                if ind_resp.has_focus() {
                                    let focus_color = if theme::resolve_dark_mode(state.theme) {
                                        pal.accent_blue
                                    } else {
                                        Color32::WHITE
                                    };
                                    ui.painter().rect_stroke(
                                        ind_rect.expand(1.0),
                                        CornerRadius::from(14.0),
                                        Stroke::new(2.0, focus_color),
                                        StrokeKind::Outside,
                                    );
                                }
                            }
                            motion::paint_click_ripple(ui, &ind_resp, ind_rect, 13.0, spec.color);
                        }
                        let ws_tip = tr(&state.settings.ui_language, spec.tooltip);
                        ind_resp.widget_info(|| {
                            let role = if spec.can_reconnect {
                                egui::Role::Button
                            } else {
                                egui::Role::Label
                            };
                            egui::WidgetInfo::labeled(role, true, ws_tip)
                        });
                        if spec.can_reconnect {
                            ind_resp = ind_resp.on_hover_cursor(CursorIcon::PointingHand);
                        }
                        ind_resp = ind_resp.on_hover_text(ws_tip);
                        if spec.can_reconnect && ind_resp.clicked() {
                            runtime.send(UiCommand::ReconnectWs);
                        }
                    }
                });
            });
        });
}

fn contacts_badge_count(state: &AppState) -> i32 {
    let mut seen_uids: HashSet<&str> = state
        .incoming_requests
        .iter()
        .map(|r| r.uid.as_str())
        .collect();
    let mut friend_count = state.incoming_requests.len();
    for item in &state.incoming_friend_requests {
        if item.recomm_type == 2
            && !item.user_id.trim().is_empty()
            && seen_uids.insert(item.user_id.as_str())
        {
            friend_count += 1;
        }
    }
    let total = friend_count.saturating_add(state.group_invitations.len());
    i32::try_from(total).unwrap_or(i32::MAX)
}

fn flush_active_drafts_on_lock(state: &AppState, runtime: &RuntimeHandle) {
    let mut draft_threads: Vec<ThreadKey> = Vec::new();
    if let Some(sel) = &state.selected_thread {
        draft_threads.push(sel.clone());
    }
    for t in &state.popout_threads {
        if !draft_threads.contains(t) {
            draft_threads.push(t.clone());
        }
    }
    for thread in draft_threads {
        if let Some(draft) = state.drafts.get(&thread)
            && (!draft.text.trim().is_empty()
                || !draft.text_styles.is_empty()
                || !draft.mentions.is_empty()
                || draft.urgency != 0)
        {
            runtime.send(UiCommand::PersistDraftRich {
                thread,
                text: draft.text.clone(),
                styles: draft.text_styles.clone(),
                mentions: draft.mentions.clone(),
                urgency: draft.urgency,
            });
        }
    }
}

fn draw_nav_quick_tools_menu(
    ui: &mut egui::Ui,
    state: &mut AppState,
    runtime: &RuntimeHandle,
) {
    let lang = state.settings.ui_language.clone();
    if ui.button(tr(&lang, "Chuyển tài khoản")).clicked() {
        runtime.send(UiCommand::RefreshSavedAccounts);
        state.modal = ModalKind::AccountSwitcher;
        ui.close();
    }
    let lock_label = if state.app_lock.enabled {
        tr(&lang, "Khóa ứng dụng")
    } else {
        tr(&lang, "Thiết lập khóa Zalo")
    };
    if ui.button(lock_label).clicked() {
        if state.app_lock.enabled {
            flush_active_drafts_on_lock(state, runtime);
            if state.qr_webcam_scanning {
                state.qr_webcam_scanning = false;
                runtime.send(UiCommand::StopQrWebcamScan);
            }
            if state.mic_test_active {
                state.mic_test_active = false;
                state.mic_test_level = 0.0;
                runtime.send(UiCommand::StopMicTest);
            }
            if state.webcam_state.active
                || state.webcam_state.recording
                || state.webcam_preview_texture.is_some()
            {
                state.webcam_state.active = false;
                state.webcam_state.recording = false;
                state.webcam_preview_texture = None;
                runtime.send(UiCommand::StopWebcamSession);
            }
            if state.video_player.is_some() {
                state.video_player = None;
            }
            state.screenshot_crop = None;
            state.doc_preview_meta = Default::default();
            state.ocr_state.loading = false;
            state.modal = ModalKind::None;
            state.reset_transient_modal_state();
            runtime.send(UiCommand::CloseVideoPlayer);
            runtime.send(UiCommand::StopVoicePlayback);
            let popouts = std::mem::take(&mut state.popout_threads);
            if !popouts.is_empty() {
                for thread in &popouts {
                    let map_key = AppState::thread_map_key(&thread.thread_id, thread.thread_type);
                    let viewport_id = egui::ViewportId::from_hash_of(("popout_thread", &map_key));
                    ui.ctx()
                        .send_viewport_cmd_to(viewport_id, egui::ViewportCommand::Close);
                    runtime.send(UiCommand::ClosePopoutThread(thread.clone()));
                }
                runtime.send(UiCommand::SetPopoutFocus(None));
            }
            state.hidden_unlocked_until_ms = 0;
            if state.conv_filter == crate::state::ConvFilter::Hidden {
                state.conv_filter = crate::state::ConvFilter::Priority;
            }
            state.clear_transient_chat_state();
            state.drop_target_thread = None;
            if let Some(prev) = &state.previous_messages_thread
                && state.conversations.iter().any(|c| {
                    c.is_hidden
                        && c.thread_id == prev.thread_id
                        && c.thread_type == prev.db_type()
                })
            {
                state.previous_messages_thread = None;
            }
            if let Some(sel) = &state.selected_thread
                && state.conversations.iter().any(|c| {
                    c.is_hidden
                        && c.thread_id == sel.thread_id
                        && c.thread_type == sel.db_type()
                })
            {
                state.selected_thread = None;
            }
            state.app_lock.locked = true;
            state.app_lock.unlock_input.clear();
            state.app_lock.unlock_error = None;
            ui.ctx()
                .data_mut(|d| d.remove_temp::<bool>(egui::Id::unique("app_lock_autofocused")));
            Popup::close_all(ui.ctx());
            runtime.send(UiCommand::LockApp);
        } else {
            state.modal = ModalKind::AppLockSetup {
                disabling: false,
                passcode: String::new(),
                confirm_passcode: String::new(),
                current_passcode: String::new(),
                timeout_mins: state.app_lock.timeout_mins,
                error: None,
            };
        }
        ui.close();
    }
    if ui.button(tr(&lang, "Lịch hẹn")).clicked() {
        state.modal = ModalKind::CalendarModal;
        ui.close();
    }
    if ui.button(tr(&lang, "Tài liệu của tôi")).clicked() {
        state.my_documents.loading = true;
        runtime.send(UiCommand::LoadMyDocuments {
            query: state.my_documents.query.clone(),
            media_type: state.my_documents.media_filter.clone(),
        });
        state.modal = ModalKind::MyDocuments;
        ui.close();
    }
    if ui.button(tr(&lang, "Thẻ ngân hàng")).clicked() {
        state.bank_transfer.target_thread = None;
        state.bank_transfer.loading = true;
        state.bank_transfer.error = None;
        state.modal = ModalKind::BankTransfer;
        ui.close();
    }
    if ui.button(tr(&lang, "Quản lý tải xuống")).clicked() {
        state.modal = ModalKind::DownloadManager;
        ui.close();
    }
    if ui.button(tr(&lang, "zCloud")).clicked() {
        state.zcloud.loading = true;
        state.zcloud.error = None;
        runtime.send(UiCommand::OpenZCloudManager);
        state.modal = ModalKind::ZCloudManager;
        ui.close();
    }
    if ui.button(tr(&lang, "Danh mục sản phẩm")).clicked() {
        state.catalog_mgr.loading = true;
        state.catalog_mgr.error = None;
        runtime.send(UiCommand::LoadCatalogs);
        state.modal = ModalKind::CatalogManager;
        ui.close();
    }
    if ui.button(tr(&lang, "Gửi tin đồng loạt")).clicked() {
        state.modal = ModalKind::BroadcastComposer;
        ui.close();
    }
    ui.separator();
    let mut always_on_top = state.settings.always_on_top;
    if ui
        .checkbox(&mut always_on_top, tr(&lang, "Luôn hiển thị trên cùng"))
        .changed()
    {
        state.settings.always_on_top = always_on_top;
        runtime.send(UiCommand::UpdateSettings(state.settings.clone()));
        ui.close();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use zalo_store::DbConversation;

    #[test]
    fn cloud_thread_detection_matches_send2me_self_and_flag() {
        let mut state = AppState::new(ThemeMode::Light);
        state.self_uid = "u_self".to_string();
        assert_eq!(cloud_thread_id(&state).as_deref(), Some("u_self"));
        assert!(is_cloud_thread(&state, &ThreadKey::user("u_self")));

        state.send2me_id = "u_cloud".to_string();
        assert_eq!(cloud_thread_id(&state).as_deref(), Some("u_cloud"));
        assert!(is_cloud_thread(&state, &ThreadKey::user("u_cloud")));
        assert!(!is_cloud_thread(&state, &ThreadKey::group("u_cloud")));
        assert!(!is_cloud_thread(&state, &ThreadKey::user("u_peer")));

        state.conversations.push(DbConversation {
            thread_id: "u_flag".to_string(),
            thread_type: 0,
            is_cloud: true,
            ..Default::default()
        });
        assert!(is_cloud_thread(&state, &ThreadKey::user("u_flag")));
    }

    #[test]
    fn ws_indicator_spec_uses_semantic_tokens_and_explicit_non_color_states() {
        let light = theme::LIGHT_PALETTE;
        assert_eq!(
            ws_indicator_spec(&AuthPhase::Initializing, WsConnectionStatus::Disconnected, &light),
            None
        );
        assert_eq!(
            ws_indicator_spec(&AuthPhase::Authenticated, WsConnectionStatus::Connected, &light),
            None
        );

        let connecting = ws_indicator_spec(
            &AuthPhase::Authenticated,
            WsConnectionStatus::Connecting,
            &light,
        )
        .expect("connecting indicator");
        assert_eq!(connecting.color, light.pin_amber);
        assert!(!connecting.can_reconnect);
        assert!(connecting.is_connecting);

        let disconnected = ws_indicator_spec(
            &AuthPhase::Authenticated,
            WsConnectionStatus::Disconnected,
            &light,
        )
        .expect("disconnected indicator");
        assert_eq!(disconnected.color, light.danger_red);
        assert!(disconnected.can_reconnect);
        assert!(!disconnected.is_connecting);
        assert_eq!(disconnected.tooltip, "Mất kết nối — Bấm để kết nối lại");
    }

    #[test]
    fn contacts_badge_count_deduplicates_incoming_requests_and_adds_group_invites() {
        let mut state = AppState::new(ThemeMode::Light);
        state.incoming_requests.push(crate::state::IncomingFriendRequest {
            uid: "u1".into(),
            display_name: "U1".into(),
            avatar: String::new(),
            message: String::new(),
            ts: 1,
        });
        state.incoming_friend_requests = vec![
            zalo_proto::RecommendedFriendItem {
                user_id: "u1".into(),
                recomm_type: 2,
                ..Default::default()
            },
            zalo_proto::RecommendedFriendItem {
                user_id: "u2".into(),
                recomm_type: 2,
                ..Default::default()
            },
            zalo_proto::RecommendedFriendItem {
                user_id: "u2".into(),
                recomm_type: 2,
                ..Default::default()
            },
            zalo_proto::RecommendedFriendItem {
                user_id: "u3".into(),
                recomm_type: 1,
                ..Default::default()
            },
            zalo_proto::RecommendedFriendItem {
                user_id: " ".into(),
                recomm_type: 2,
                ..Default::default()
            },
        ];
        state.group_invitations.push(zalo_proto::GroupInvitationItem {
            group_id: "g1".into(),
            ..Default::default()
        });
        assert_eq!(contacts_badge_count(&state), 3);
    }

    #[test]
    fn self_online_dot_respects_connection_invisible_mode_and_privacy_setting() {
        let mut state = AppState::new(ThemeMode::Light);
        state.self_uid = "me".into();
        assert!(!should_show_self_online_dot(&state));

        state.ws_status = WsConnectionStatus::Connected;
        assert!(should_show_self_online_dot(&state));

        state.users.insert(
            "me".into(),
            zalo_store::DbUser {
                uid: "me".into(),
                user_mode: USER_MODE_INVISIBLE,
                ..Default::default()
            },
        );
        assert!(!should_show_self_online_dot(&state));

        if let Some(me) = state.users.get_mut("me") {
            me.user_mode = USER_MODE_AVAILABLE;
        }
        assert!(should_show_self_online_dot(&state));

        state.account_settings_loaded = true;
        state.account_settings.show_online_status = 0;
        assert!(!should_show_self_online_dot(&state));

        state.account_settings.show_online_status = 1;
        assert!(should_show_self_online_dot(&state));
    }

    #[test]
    fn self_online_dot_color_tracks_user_mode_and_privacy_setting() {
        let pal = theme::LIGHT_PALETTE;
        let mut state = AppState::new(ThemeMode::Light);
        state.self_uid = "me".into();
        state.ws_status = WsConnectionStatus::Disconnected;
        assert_eq!(self_online_dot_color(&state, &pal), None);

        state.ws_status = WsConnectionStatus::Connected;
        assert_eq!(self_online_dot_color(&state, &pal), Some(pal.online_green));

        state.users.insert(
            "me".into(),
            zalo_store::DbUser {
                uid: "me".into(),
                user_mode: crate::state::USER_MODE_AWAY,
                ..Default::default()
            },
        );
        assert_eq!(self_online_dot_color(&state, &pal), Some(pal.pin_amber));

        if let Some(me) = state.users.get_mut("me") {
            me.user_mode = crate::state::USER_MODE_BUSY;
        }
        assert_eq!(self_online_dot_color(&state, &pal), Some(pal.danger_red));

        if let Some(me) = state.users.get_mut("me") {
            me.user_mode = USER_MODE_INVISIBLE;
        }
        assert_eq!(self_online_dot_color(&state, &pal), None);

        if let Some(me) = state.users.get_mut("me") {
            me.user_mode = USER_MODE_AVAILABLE;
        }
        state.account_settings_loaded = true;
        state.account_settings.show_online_status = 0;
        assert_eq!(self_online_dot_color(&state, &pal), None);
    }
}
