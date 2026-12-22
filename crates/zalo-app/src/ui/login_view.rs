use std::collections::hash_map::DefaultHasher;
use std::hash::{Hash, Hasher};
use std::time::Duration;

use egui::{
    Align, Align2, Color32, CornerRadius, CursorIcon, FontId, Frame, Id, Key, Label, Layout,
    Margin, OpenUrl, Rect, RichText, ScrollArea, Sense, Shadow, Stroke, StrokeKind, TextEdit,
    UiBuilder, Vec2, pos2,
};
use zalo_proto::SupportCountry;

use crate::i18n::tr;
use crate::runtime::RuntimeHandle;
use crate::state::{AppState, AuthPhase, LoginMethod, QrSessionMode, UiCommand};
use crate::theme::{self, ThemeMode, ZaloPalette};
use crate::ui::avatar;
use crate::ui::icons::{self, IconKind};
use crate::ui::motion;

trait OtpFieldExt {
    fn non_empty_str(&self) -> Option<&str>;
}

impl OtpFieldExt for String {
    fn non_empty_str(&self) -> Option<&str> {
        let s = self.trim();
        (!s.is_empty()).then_some(s)
    }
}

impl OtpFieldExt for Option<String> {
    fn non_empty_str(&self) -> Option<&str> {
        self.as_deref().map(str::trim).filter(|s| !s.is_empty())
    }
}

const DEFAULT_QR_TIMEOUT_SECS: i64 = 100;
const SECURITY_QUESTION_TIMEOUT_SECS: i64 = 30;
const REPAINT_TICK_MS: u64 = 250;

fn format_countdown_mm_ss(remaining_secs: i64) -> String {
    let clamped = remaining_secs.max(0);
    let mins = clamped / 60;
    let secs = clamped % 60;
    format!("{mins:02}:{secs:02}")
}

fn qr_remaining_secs(generated_at_ms: i64, timeout_secs: u64, now_ms: i64) -> i64 {
    let total = if timeout_secs == 0 {
        DEFAULT_QR_TIMEOUT_SECS
    } else {
        i64::try_from(timeout_secs).unwrap_or(DEFAULT_QR_TIMEOUT_SECS)
    };
    let elapsed = (now_ms - generated_at_ms).max(0) / 1000;
    (total - elapsed).max(0)
}

fn ceil_millis_to_secs(diff_ms: i64) -> i64 {
    if diff_ms <= 0 {
        0
    } else {
        diff_ms.saturating_add(999) / 1000
    }
}

fn rate_limit_remaining_secs(retry_until_ms: i64, now_ms: i64) -> i64 {
    ceil_millis_to_secs(retry_until_ms.saturating_sub(now_ms))
}

fn security_question_remaining_secs(question_received_ms: i64, now_ms: i64) -> i64 {
    let elapsed = (now_ms - question_received_ms).max(0) / 1000;
    (SECURITY_QUESTION_TIMEOUT_SECS - elapsed).max(0)
}

fn captcha_remaining_secs(expires_at_ms: i64, now_ms: i64) -> i64 {
    if expires_at_ms <= 0 {
        return 0;
    }
    ceil_millis_to_secs(expires_at_ms.saturating_sub(now_ms))
}

fn is_captcha_expired(expires_at_ms: i64, now_ms: i64) -> bool {
    expires_at_ms > 0 && now_ms >= expires_at_ms
}

fn country_matches_query(country: &SupportCountry, query: &str) -> bool {
    let q = query.trim().to_lowercase();
    if q.is_empty() {
        return true;
    }
    let q_code = q.strip_prefix('+').unwrap_or(&q);
    country.country_name.to_lowercase().contains(&q)
        || country.iso_country_code.to_lowercase().contains(&q)
        || (!q_code.is_empty() && country.country_code.to_lowercase().contains(q_code))
}

fn filter_countries<'a>(
    often: &'a [SupportCountry],
    all: &'a [SupportCountry],
    query: &str,
) -> (Vec<&'a SupportCountry>, Vec<&'a SupportCountry>) {
    if query.trim().is_empty() {
        return (often.iter().collect(), all.iter().collect());
    }

    let mut matched: Vec<&'a SupportCountry> = all
        .iter()
        .filter(|c| country_matches_query(c, query))
        .collect();
    for c in often {
        if country_matches_query(c, query)
            && !matched.iter().any(|existing| {
                existing.iso_country_code.eq_ignore_ascii_case(&c.iso_country_code)
                    && existing.country_code == c.country_code
            })
        {
            matched.push(c);
        }
    }
    (Vec::new(), matched)
}

fn validate_password_login_inputs(
    lang: &str,
    phone: &str,
    password: &str,
    captcha_text: &str,
    captcha_token: &str,
) -> Result<(), &'static str> {
    if phone.trim().is_empty() {
        return Err(tr(lang, "Vui lòng nhập số điện thoại."));
    }
    if password.is_empty() {
        return Err(tr(lang, "Vui lòng nhập mật khẩu."));
    }
    if captcha_token.trim().is_empty() {
        return Err(tr(lang, "Vui lòng chờ hoặc tải lại mã xác thực."));
    }
    if captcha_text.trim().is_empty() {
        return Err(tr(lang, "Vui lòng nhập mã xác thực."));
    }
    Ok(())
}

fn validate_enterprise_login_inputs(
    lang: &str,
    email: &str,
    password: &str,
    captcha_text: &str,
    captcha_token: &str,
) -> Result<(), &'static str> {
    let trimmed = email.trim();
    if trimmed.is_empty() || !trimmed.contains('@') {
        return Err(tr(lang, "Vui lòng nhập email doanh nghiệp hợp lệ."));
    }
    if password.is_empty() {
        return Err(tr(lang, "Vui lòng nhập mật khẩu."));
    }
    if captcha_token.trim().is_empty() {
        return Err(tr(lang, "Vui lòng chờ hoặc tải lại mã xác thực."));
    }
    if captcha_text.trim().is_empty() {
        return Err(tr(lang, "Vui lòng nhập mã xác thực."));
    }
    Ok(())
}

fn reset_otp_flow_state(state: &mut AppState) {
    state.password_login.auth_otp_sent = false;
    state.password_login.auth_otp_code.clear();
    state.password_login.auth_otp_token = Default::default();
    state.password_login.auth_otp_enk = Default::default();
    state.password_login.auth_new_password.clear();
    state.password_login.auth_confirm_password.clear();
    state.password_login.auth_otp_status = Default::default();
}

fn switch_login_method(state: &mut AppState, runtime: &RuntimeHandle, method: LoginMethod) {
    state.password_login.method = method;
    state.password_login.country_dropdown_open = false;
    state.password_login.error_message = None;
    state.password_login.submitting = false;
    state.password_login.security_question = None;
    state.password_login.selected_answers.clear();
    state.password_login.question_received_ms = 0;
    state.password_login.captcha_text.clear();
    state.password_login.captcha_loading = method != LoginMethod::Qr;
    reset_otp_flow_state(state);
    runtime.send(UiCommand::SwitchLoginMethod(method));
}

fn login_proxy_error_id() -> Id {
    Id::unique("login_proxy_error")
}

fn is_valid_proxy_url(raw: &str) -> bool {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return true;
    }
    if trimmed.chars().any(|c| c.is_whitespace() || c.is_control()) {
        return false;
    }
    let lower = trimmed.to_ascii_lowercase();
    let rest = [
        "http://",
        "https://",
        "socks5://",
        "socks5h://",
        "socks4://",
        "socks4a://",
    ]
    .iter()
    .find_map(|prefix| lower.strip_prefix(prefix));
    let Some(authority) = rest else {
        return false;
    };
    let host_part = authority.split('/').next().unwrap_or("");
    let host_only = host_part.rsplit('@').next().unwrap_or("");
    !host_only.is_empty() && !host_only.starts_with(':')
}

fn toggle_security_answer(selected: &mut Vec<String>, answer_type: i32, choice_id: &str) {
    if answer_type == 1 {
        if selected.iter().any(|id| id == choice_id) {
            selected.retain(|id| id != choice_id);
        } else {
            selected.push(choice_id.to_string());
        }
    } else {
        selected.clear();
        selected.push(choice_id.to_string());
    }
}

fn can_restart_qr(phase: &AuthPhase) -> bool {
    let now_ms = chrono::Utc::now().timestamp_millis();
    match phase {
        AuthPhase::QrExpired | AuthPhase::QrDeclined | AuthPhase::Error(_) => true,
        AuthPhase::QrReady {
            generated_at_ms,
            timeout_secs,
            ..
        } => qr_remaining_secs(*generated_at_ms, *timeout_secs, now_ms) == 0,
        AuthPhase::QrRateLimited { retry_until_ms, .. } => {
            rate_limit_remaining_secs(*retry_until_ms, now_ms) == 0
        }
        _ => false,
    }
}

pub fn draw(ui: &mut egui::Ui, state: &mut AppState, runtime: &RuntimeHandle) {
    let pal = theme::resolve_palette(
        state.theme,
        state.settings.accent_preset,
        state.settings.high_contrast_override,
    );
    let dark_mode = theme::resolve_dark_mode(state.theme);
    let phase = state.auth_phase.clone();

    if state.password_login.method == LoginMethod::Qr && can_restart_qr(&phase) {
        let restart_pressed = ui.input_mut(|i| {
            i.consume_key(egui::Modifiers::NONE, Key::F5)
                || i.consume_key(egui::Modifiers::COMMAND, Key::R)
        });
        if restart_pressed {
            runtime.send(UiCommand::RestartQrLogin);
        }
    }

    egui::CentralPanel::default()
        .frame(Frame::new().fill(pal.chat_bg))
        .show(ui, |ui| {
            let avail = ui.available_size();
            let card_w = 420.0_f32.min((avail.x - 32.0).max(280.0));
            let qr_size = if avail.y < 680.0 { 184.0 } else { 208.0 };
            let top_pad = ((avail.y - 580.0) * 0.36).max(18.0);
            let inner_w = (card_w - 56.0).max(220.0);

            ScrollArea::vertical()
                .id_salt("login_view_scroll")
                .auto_shrink([false, false])
                .show(ui, |ui| {
                    ui.vertical_centered(|ui| {
                        ui.add_space(top_pad);

                        Frame::new()
                            .fill(pal.card_bg)
                            .corner_radius(CornerRadius::same(16))
                            .inner_margin(Margin::symmetric(28, 24))
                            .stroke(Stroke::new(1.0, pal.border))
                            .shadow(theme::modal_shadow(dark_mode))
                            .show(ui, |ui| {
                                ui.set_width(inner_w);
                                ui.vertical_centered(|ui| {
                                    draw_card_header(ui, state, &pal, &phase);
                                    draw_card_body(ui, state, runtime, &pal, &phase, qr_size, inner_w);
                                });
                            });

                        ui.add_space(12.0);
                        draw_footer_bar(ui, state, runtime, &pal, card_w);
                        ui.add_space(16.0);
                    });
                });
        });
}

fn draw_card_header(
    ui: &mut egui::Ui,
    state: &AppState,
    pal: &ZaloPalette,
    phase: &AuthPhase,
) {
    let lang = state.settings.ui_language.as_str();
    ui.label(theme::bold("Zalo", 32.0, pal.accent_blue));
    ui.add_space(4.0);
    let subtitle = match phase {
        AuthPhase::Initializing | AuthPhase::ConnectingSession => {
            tr(lang, "Khôi phục phiên đăng nhập")
        }
        AuthPhase::RestoreNetworkError(_) => tr(lang, "Đăng nhập tài khoản Zalo"),
        AuthPhase::Authenticated => "",
        _ => match state.password_login.method {
            LoginMethod::Qr => tr(lang, "Đăng nhập qua mã QR"),
            LoginMethod::PhonePassword => {
                if state.password_login.security_question.is_some() {
                    tr(lang, "Xác minh đăng nhập")
                } else {
                    tr(lang, "Đăng nhập với mật khẩu")
                }
            }
            LoginMethod::Enterprise => {
                if state.password_login.security_question.is_some() {
                    tr(lang, "Xác minh đăng nhập")
                } else {
                    tr(lang, "Đăng nhập doanh nghiệp")
                }
            }
            LoginMethod::ResetPassword => tr(lang, "Đặt lại mật khẩu"),
            LoginMethod::Register => tr(lang, "Đăng ký tài khoản"),
        },
    };
    if !subtitle.is_empty() {
        ui.label(
            RichText::new(subtitle)
                .size(theme::scaled_size(14.0))
                .color(pal.text_secondary),
        );
    }
    ui.add_space(16.0);
}

fn draw_card_body(
    ui: &mut egui::Ui,
    state: &mut AppState,
    runtime: &RuntimeHandle,
    pal: &ZaloPalette,
    phase: &AuthPhase,
    qr_size: f32,
    inner_w: f32,
) {
    if matches!(phase, AuthPhase::Authenticated) {
        return;
    }

    let method_tag: u8 = match state.password_login.method {
        LoginMethod::Qr => 0,
        LoginMethod::PhonePassword => 1,
        LoginMethod::Enterprise => 2,
        LoginMethod::ResetPassword => 3,
        LoginMethod::Register => 4,
    };
    let mut hasher = DefaultHasher::new();
    std::mem::discriminant(phase).hash(&mut hasher);
    method_tag.hash(&mut hasher);
    let trigger_key = hasher.finish();
    let enter_t = motion::enter_t(ui.ctx(), Id::unique("login_card_body_enter"), trigger_key, 0.14);
    let body_alpha = 0.4 + 0.6 * enter_t;

    match phase {
        AuthPhase::Initializing | AuthPhase::ConnectingSession => {
            ui.scope(|ui| {
                if body_alpha < 0.999 {
                    ui.multiply_opacity(body_alpha);
                }
                draw_restoring_state(ui, state, runtime, pal);
            });
        }
        AuthPhase::RestoreNetworkError(msg) => {
            ui.scope(|ui| {
                if body_alpha < 0.999 {
                    ui.multiply_opacity(body_alpha);
                }
                draw_restore_network_error(ui, state, runtime, pal, msg, inner_w);
            });
        }
        AuthPhase::Authenticated => {}
        _ => {
            draw_method_tabs(ui, state, runtime, pal, inner_w);
            ui.add_space(16.0);
            ui.scope(|ui| {
                if body_alpha < 0.999 {
                    ui.multiply_opacity(body_alpha);
                }
                match state.password_login.method {
                    LoginMethod::Qr => {
                        draw_qr_phase(ui, state, runtime, pal, phase, qr_size, inner_w);
                    }
                    LoginMethod::PhonePassword => {
                        draw_password_login(ui, state, runtime, pal, inner_w);
                    }
                    LoginMethod::Enterprise => {
                        draw_enterprise_login(ui, state, runtime, pal, inner_w);
                    }
                    LoginMethod::ResetPassword => {
                        draw_otp_auth_flow(ui, state, runtime, pal, inner_w, false);
                    }
                    LoginMethod::Register => {
                        draw_otp_auth_flow(ui, state, runtime, pal, inner_w, true);
                    }
                }
            });
            if !state.account_switch.accounts.is_empty() {
                draw_saved_accounts_strip(ui, state, runtime, pal, inner_w);
            }
        }
    }
}

fn draw_saved_accounts_strip(
    ui: &mut egui::Ui,
    state: &mut AppState,
    runtime: &RuntimeHandle,
    pal: &ZaloPalette,
    inner_w: f32,
) {
    let accounts = state.account_switch.accounts.clone();
    if accounts.is_empty() {
        return;
    }
    let switching = state.account_switch.switching;
    let active_uid = state.account_switch.active_uid.clone();
    let confirm_id = Id::unique("login_remove_saved_acc_uid");
    let mut confirm_remove_uid = ui
        .ctx()
        .data(|d| d.get_temp::<Option<String>>(confirm_id).unwrap_or(None));
    let mut clicked_uid: Option<String> = None;

    let lang = state.settings.ui_language.clone();
    ui.add_space(14.0);
    ui.allocate_ui_with_layout(
        Vec2::new(inner_w, 0.0),
        Layout::top_down(Align::Center),
        |ui| {
            ui.separator();
            ui.add_space(8.0);
            ui.label(
                RichText::new(tr(&lang, "Tài khoản đã lưu"))
                    .size(theme::scaled_size(12.0))
                    .color(pal.text_secondary),
            );
            ui.add_space(6.0);
            ScrollArea::horizontal()
                .id_salt("login_saved_accounts_strip")
                .max_width(inner_w)
                .auto_shrink([true, true])
                .show(ui, |ui| {
                    ui.horizontal(|ui| {
                        ui.spacing_mut().item_spacing.x = 8.0;
                        for acc in &accounts {
                            let label_name = if acc.display_name.trim().is_empty() {
                                acc.uid.clone()
                            } else {
                                acc.display_name.clone()
                            };
                            let is_active = active_uid.as_deref() == Some(acc.uid.as_str());
                            let is_web = acc.api_type == zalo_proto::version::DEFAULT_API_TYPE;
                            let pill_w = if is_web {
                                178.0_f32
                            } else {
                                154.0_f32
                            }
                            .min((inner_w - 8.0).max(112.0));
                            let pill_h = 34.0_f32;
                            let (rect, resp) = ui.allocate_exact_size(
                                Vec2::new(pill_w, pill_h),
                                if switching {
                                    Sense::hover()
                                } else {
                                    Sense::click()
                                },
                            );
                            let bg = if resp.hovered() && !switching {
                                pal.hover_bg
                            } else if is_active {
                                pal.selected_bg
                            } else {
                                pal.input_bg
                            };
                            let stroke = if is_active {
                                Stroke::new(1.2, pal.accent_blue)
                            } else {
                                Stroke::new(1.0, pal.border)
                            };
                            ui.painter().rect(
                                rect,
                                CornerRadius::same(17),
                                bg,
                                stroke,
                                StrokeKind::Inside,
                            );

                            let close_size = 18.0_f32;
                            let close_rect = Rect::from_center_size(
                                pos2(rect.right() - 14.0, rect.center().y),
                                Vec2::splat(close_size),
                            );
                            let close_resp = ui
                                .interact(
                                    close_rect,
                                    Id::unique(("saved_acc_remove_btn", &acc.uid)),
                                    if switching {
                                        Sense::hover()
                                    } else {
                                        Sense::click()
                                    },
                                )
                                .on_hover_cursor(CursorIcon::PointingHand)
                                .on_hover_text(tr(&lang, "Xóa khỏi danh sách đã lưu"));
                            if close_resp.hovered() && !switching {
                                ui.painter().circle_filled(
                                    close_rect.center(),
                                    8.5,
                                    pal.danger_banner_bg,
                                );
                            }
                            icons::paint_icon(
                                ui.painter(),
                                close_rect.center(),
                                9.5,
                                IconKind::Close,
                                if close_resp.hovered() && !switching {
                                    pal.danger_red
                                } else {
                                    pal.text_muted
                                },
                            );

                            let content_rect = Rect::from_min_max(
                                pos2(rect.left() + 6.0, rect.top() + 4.0),
                                pos2(close_rect.left() - 2.0, rect.bottom() - 4.0),
                            );
                            let mut pill_ui = ui.new_child(
                                UiBuilder::new()
                                    .max_rect(content_rect)
                                    .layout(Layout::left_to_right(Align::Center)),
                            );
                            pill_ui.spacing_mut().item_spacing.x = 6.0;
                            let _ = avatar::draw_avatar_static_on(
                                &mut pill_ui,
                                state,
                                runtime,
                                pal,
                                &acc.avatar,
                                &label_name,
                                24.0,
                                false,
                                false,
                                bg,
                            );
                            if is_web {
                                Frame::new()
                                    .fill(if is_active {
                                        pal.card_bg
                                    } else {
                                        pal.selected_bg
                                    })
                                    .corner_radius(CornerRadius::same(6))
                                    .inner_margin(Margin::symmetric(5, 1))
                                    .show(&mut pill_ui, |ui| {
                                        ui.label(theme::semibold("Web", 10.0, pal.accent_blue));
                                    });
                            }
                            pill_ui.add(
                                Label::new(
                                    RichText::new(&label_name)
                                        .size(theme::scaled_size(12.0))
                                        .color(pal.text_primary),
                                )
                                .selectable(false)
                                .truncate(),
                            );

                            if close_resp.clicked() && !switching {
                                confirm_remove_uid = Some(acc.uid.clone());
                            } else {
                                let r = if switching {
                                    resp
                                } else {
                                    resp.on_hover_cursor(CursorIcon::PointingHand)
                                };
                                if r.on_hover_text(format!("{} {label_name}", tr(&lang, "Chuyển sang")))
                                    .clicked()
                                    && !switching
                                {
                                    clicked_uid = Some(acc.uid.clone());
                                }
                            }
                        }
                    });
                });

            if let Some(target_uid) = confirm_remove_uid.clone()
                && let Some(acc) = accounts.iter().find(|a| a.uid == target_uid)
            {
                let target_name = if acc.display_name.trim().is_empty() {
                    acc.uid.clone()
                } else {
                    acc.display_name.clone()
                };
                ui.add_space(6.0);
                Frame::new()
                    .fill(pal.danger_banner_bg)
                    .corner_radius(CornerRadius::same(8))
                    .inner_margin(Margin::symmetric(10, 6))
                    .stroke(Stroke::new(1.0, pal.danger_red.gamma_multiply(0.35)))
                    .show(ui, |ui| {
                        ui.horizontal_wrapped(|ui| {
                            ui.spacing_mut().item_spacing = Vec2::splat(6.0);
                            ui.label(
                                RichText::new(format!(
                                    "{} \"{target_name}\"?",
                                    tr(&lang, "Xóa tài khoản")
                                ))
                                .size(theme::scaled_size(12.0))
                                .color(pal.text_primary),
                            );
                            if ui
                                .add(
                                    egui::Button::new(theme::semibold(
                                        tr(&lang, "Xóa"),
                                        11.5,
                                        Color32::WHITE,
                                    ))
                                    .fill(pal.danger_btn_bg)
                                    .corner_radius(CornerRadius::same(6))
                                    .min_size(Vec2::new(48.0, 24.0)),
                                )
                                .on_hover_cursor(CursorIcon::PointingHand)
                                .clicked()
                            {
                                runtime.send(UiCommand::RemoveSavedAccount(target_uid.clone()));
                                state.account_switch.accounts.retain(|a| a.uid != target_uid);
                                confirm_remove_uid = None;
                            }
                            if ui
                                .add(
                                    egui::Button::new(
                                        RichText::new(tr(&lang, "Hủy"))
                                            .size(theme::scaled_size(11.5))
                                            .color(pal.text_primary),
                                    )
                                    .fill(pal.input_bg)
                                    .stroke(Stroke::new(1.0, pal.border))
                                    .corner_radius(CornerRadius::same(6))
                                    .min_size(Vec2::new(48.0, 24.0)),
                                )
                                .on_hover_cursor(CursorIcon::PointingHand)
                                .clicked()
                            {
                                confirm_remove_uid = None;
                            }
                        });
                    });
            }
        },
    );

    ui.ctx()
        .data_mut(|d| d.insert_temp(confirm_id, confirm_remove_uid));

    if let Some(uid) = clicked_uid {
        state.account_switch.switching = true;
        runtime.send(UiCommand::SwitchAccount(uid));
    }
}

fn draw_restoring_state(
    ui: &mut egui::Ui,
    state: &AppState,
    runtime: &RuntimeHandle,
    pal: &ZaloPalette,
) {
    let lang = state.settings.ui_language.as_str();
    ui.add_space(20.0);
    ui.add(egui::Spinner::new().size(36.0).color(pal.accent_blue));
    ui.add_space(14.0);
    ui.label(theme::semibold(
        tr(lang, "Đang kết nối lại phiên đăng nhập..."),
        14.0,
        pal.text_primary,
    ));
    ui.add_space(18.0);
    let abort_btn = egui::Button::new(
        RichText::new(tr(lang, "Hủy & đăng nhập mới"))
            .size(theme::scaled_size(12.5))
            .color(pal.accent_blue),
    )
    .frame(false);
    if ui
        .add(abort_btn)
        .on_hover_cursor(CursorIcon::PointingHand)
        .clicked()
    {
        runtime.send(UiCommand::AbortRestoreToFreshLogin);
    }
    ui.add_space(16.0);
}

fn draw_restore_network_error(
    ui: &mut egui::Ui,
    state: &AppState,
    runtime: &RuntimeHandle,
    pal: &ZaloPalette,
    msg: &str,
    inner_w: f32,
) {
    let lang = state.settings.ui_language.as_str();
    let body_msg = if msg.trim().is_empty() {
        tr(lang, "Vui lòng kiểm tra kết nối mạng hoặc cài đặt Proxy rồi thử lại.")
    } else {
        tr(lang, msg.trim())
    };

    Frame::new()
        .fill(pal.danger_banner_bg)
        .corner_radius(CornerRadius::same(10))
        .inner_margin(Margin::symmetric(14, 12))
        .stroke(Stroke::new(1.0, pal.danger_red.gamma_multiply(0.35)))
        .show(ui, |ui| {
            let box_w = (inner_w - 28.0).max(160.0);
            ui.set_width(box_w);
            ui.allocate_ui_with_layout(
                Vec2::new(box_w, 0.0),
                Layout::top_down(Align::Center),
                |ui| {
                    ui.label(theme::semibold(
                        tr(lang, "Không thể kết nối máy chủ"),
                        14.0,
                        pal.danger_red,
                    ));
                    ui.add_space(6.0);
                    ui.add(
                        egui::Label::new(
                            RichText::new(body_msg)
                                .size(theme::scaled_size(12.5))
                                .color(pal.text_primary),
                        )
                        .wrap(),
                    );
                },
            );
        });

    ui.add_space(18.0);
    if full_primary_button(ui, pal, inner_w, tr(lang, "Thử kết nối lại"), true).clicked() {
        runtime.send(UiCommand::RetrySessionRestore);
    }
    ui.add_space(10.0);
    if full_secondary_button(ui, pal, inner_w, tr(lang, "Đăng nhập tài khoản khác")).clicked() {
        runtime.send(UiCommand::AbortRestoreToFreshLogin);
    }
    ui.add_space(6.0);
}

fn draw_method_tabs(
    ui: &mut egui::Ui,
    state: &mut AppState,
    runtime: &RuntimeHandle,
    pal: &ZaloPalette,
    inner_w: f32,
) {
    let lang = state.settings.ui_language.clone();
    let dark_surface = theme::resolve_dark_mode(state.theme);
    let tab_row_h = (32.0 * theme::current_font_scale().max(1.0)).round();
    let tabs = [
        (LoginMethod::Qr, tr(&lang, "Mã QR")),
        (LoginMethod::PhonePassword, tr(&lang, "Số điện thoại")),
        (LoginMethod::Enterprise, tr(&lang, "Doanh nghiệp")),
        (LoginMethod::Register, tr(&lang, "Đăng ký")),
    ];
    Frame::new()
        .fill(pal.input_bg)
        .corner_radius(CornerRadius::same(10))
        .inner_margin(Margin::same(4))
        .stroke(Stroke::new(1.0, pal.border))
        .show(ui, |ui| {
            let container_w = (inner_w - 8.0).max(180.0);
            let single_row = container_w >= 316.0;
            let gap = 4.0;
            let cols = if single_row { 4.0 } else { 2.0 };
            let tab_w = ((container_w - gap * (cols - 1.0)) / cols).max(60.0);
            ui.allocate_ui_with_layout(
                Vec2::new(container_w, if single_row { tab_row_h } else { tab_row_h * 2.0 + gap }),
                Layout::left_to_right(Align::Center).with_main_wrap(!single_row),
                |ui| {
                    ui.spacing_mut().item_spacing = Vec2::splat(gap);
                    let pill_idx = ui.painter().add(egui::Shape::Noop);
                    let mut active_rect: Option<Rect> = None;
                    for (method, label) in tabs {
                        let active = state.password_login.method == method;
                        let text = if active {
                            theme::semibold(label, 11.5, pal.accent_blue)
                        } else {
                            theme::regular(label, 11.5, pal.text_secondary)
                        };
                        let resp = ui
                            .add(
                                egui::Button::new(text)
                                    .fill(Color32::TRANSPARENT)
                                    .stroke(Stroke::NONE)
                                    .corner_radius(CornerRadius::same(7))
                                    .min_size(Vec2::new(tab_w, tab_row_h)),
                            )
                            .on_hover_cursor(CursorIcon::PointingHand);
                        resp.widget_info(|| {
                            egui::WidgetInfo::labeled(egui::Role::Button, true, label)
                        });
                        motion::paint_press_feedback(ui, &resp, 7.0, dark_surface);
                        if resp.clicked() && !active {
                            switch_login_method(state, runtime, method);
                        }
                        if state.password_login.method == method {
                            active_rect = Some(resp.rect);
                        }
                    }
                    if let Some(target_rect) = active_rect {
                        let (pill_left, pill_right) = motion::slide_range(
                            ui.ctx(),
                            Id::unique("login_method_tab_slide"),
                            target_rect.left(),
                            target_rect.right(),
                            motion::DUR_TAB_SLIDE,
                        );
                        let (pill_top, pill_bottom) = motion::slide_range(
                            ui.ctx(),
                            Id::unique("login_method_tab_slide_y"),
                            target_rect.top(),
                            target_rect.bottom(),
                            motion::DUR_TAB_SLIDE,
                        );
                        let pill_rect = Rect::from_min_max(
                            pos2(pill_left, pill_top),
                            pos2(pill_right, pill_bottom),
                        );
                        ui.painter().set(
                            pill_idx,
                            egui::Shape::Rect(egui::epaint::RectShape::new(
                                pill_rect,
                                CornerRadius::same(7),
                                pal.card_bg,
                                Stroke::new(1.0, pal.border),
                                StrokeKind::Inside,
                            )),
                        );
                    }
                },
            );
        });
}

fn draw_qr_session_mode_selector(
    ui: &mut egui::Ui,
    state: &mut AppState,
    runtime: &RuntimeHandle,
    pal: &ZaloPalette,
    inner_w: f32,
    lang: &str,
) {
    let dark_surface = theme::resolve_dark_mode(state.theme);
    let scale = theme::current_font_scale().max(1.0);
    let row_h = (28.0 * scale).round();
    let modes = [
        (
            QrSessionMode::Desktop,
            tr(lang, "Máy tính"),
            tr(lang, "Đầy đủ tính năng gồm sao lưu sang điện thoại"),
        ),
        (
            QrSessionMode::Web,
            tr(lang, "Web (song song)"),
            tr(lang, "Dùng song song với Zalo PC mà không bị đăng xuất"),
        ),
    ];
    Frame::new()
        .fill(pal.input_bg)
        .corner_radius(CornerRadius::same(9))
        .inner_margin(Margin::same(3))
        .stroke(Stroke::new(1.0, pal.border))
        .show(ui, |ui| {
            let container_w = (inner_w - 6.0).max(160.0);
            let gap = 4.0;
            let btn_w = ((container_w - gap) / 2.0).max(60.0);
            ui.allocate_ui_with_layout(
                Vec2::new(container_w, row_h),
                Layout::left_to_right(Align::Center),
                |ui| {
                    ui.spacing_mut().item_spacing = Vec2::splat(gap);
                    let pill_idx = ui.painter().add(egui::Shape::Noop);
                    let mut active_rect: Option<Rect> = None;
                    for (mode, label, tooltip) in modes {
                        let active = state.password_login.qr_session_mode == mode;
                        let text = if active {
                            theme::semibold(label, 11.5, pal.accent_blue)
                        } else {
                            theme::regular(label, 11.5, pal.text_secondary)
                        };
                        let resp = ui
                            .add(
                                egui::Button::new(text)
                                    .fill(Color32::TRANSPARENT)
                                    .stroke(Stroke::NONE)
                                    .corner_radius(CornerRadius::same(6))
                                    .min_size(Vec2::new(btn_w, row_h)),
                            )
                            .on_hover_cursor(CursorIcon::PointingHand)
                            .on_hover_text(tooltip);
                        resp.widget_info(|| {
                            egui::WidgetInfo::labeled(egui::Role::Button, true, label)
                        });
                        motion::paint_press_feedback(ui, &resp, 6.0, dark_surface);
                        if resp.clicked() && !active {
                            state.password_login.qr_session_mode = mode;
                            runtime.send(UiCommand::SetQrSessionMode(mode));
                        }
                        if state.password_login.qr_session_mode == mode {
                            active_rect = Some(resp.rect);
                        }
                    }
                    if let Some(target_rect) = active_rect {
                        let (pill_left, pill_right) = motion::slide_range(
                            ui.ctx(),
                            Id::unique("qr_session_mode_slide"),
                            target_rect.left(),
                            target_rect.right(),
                            motion::DUR_TAB_SLIDE,
                        );
                        let pill_rect = Rect::from_min_max(
                            pos2(pill_left, target_rect.top()),
                            pos2(pill_right, target_rect.bottom()),
                        );
                        ui.painter().set(
                            pill_idx,
                            egui::Shape::Rect(egui::epaint::RectShape::new(
                                pill_rect,
                                CornerRadius::same(6),
                                pal.card_bg,
                                Stroke::new(1.0, pal.border),
                                StrokeKind::Inside,
                            )),
                        );
                    }
                },
            );
        });
}

fn draw_qr_phase(
    ui: &mut egui::Ui,
    state: &mut AppState,
    runtime: &RuntimeHandle,
    pal: &ZaloPalette,
    phase: &AuthPhase,
    qr_size: f32,
    inner_w: f32,
) {
    let lang = state.settings.ui_language.clone();
    if !matches!(phase, AuthPhase::QrScanned { .. }) {
        draw_qr_session_mode_selector(ui, state, runtime, pal, inner_w, &lang);
        ui.add_space(12.0);
    }
    match phase {
        AuthPhase::QrGenerating => {
            Frame::new()
                .fill(pal.input_bg)
                .corner_radius(CornerRadius::same(12))
                .inner_margin(Margin::same(12))
                .stroke(Stroke::new(1.0, pal.border))
                .show(ui, |ui| {
                    ui.allocate_ui_with_layout(
                        Vec2::splat(qr_size),
                        Layout::centered_and_justified(egui::Direction::TopDown),
                        |ui| {
                            ui.add(egui::Spinner::new().size(34.0).color(pal.accent_blue));
                        },
                    );
                });
            ui.add_space(14.0);
            ui.label(
                RichText::new(tr(&lang, "Đang tạo mã QR..."))
                    .size(theme::scaled_size(13.5))
                    .color(pal.text_secondary),
            );
            ui.add_space(16.0);
        }
        AuthPhase::QrReady {
            code: _,
            generated_at_ms,
            timeout_secs,
        } => {
            let now_ms = chrono::Utc::now().timestamp_millis();
            let remaining = qr_remaining_secs(*generated_at_ms, *timeout_secs, now_ms);
            let is_expiring = remaining > 0 && remaining <= 15;
            ui.ctx()
                .request_repaint_after(Duration::from_millis(REPAINT_TICK_MS));

            Frame::new()
                .fill(Color32::WHITE)
                .corner_radius(CornerRadius::same(12))
                .inner_margin(Margin::same(12))
                .stroke(Stroke::new(1.0, pal.border))
                .shadow(Shadow {
                    offset: [0, 3],
                    blur: 12,
                    spread: 0,
                    color: Color32::from_black_alpha(18),
                })
                .show(ui, |ui| {
                    if let Some(tex) = &state.qr_texture {
                        let img = egui::Image::new(tex)
                            .fit_to_exact_size(Vec2::splat(qr_size))
                            .corner_radius(CornerRadius::same(4));
                        ui.add(img);
                    } else {
                        ui.allocate_ui_with_layout(
                            Vec2::splat(qr_size),
                            Layout::centered_and_justified(egui::Direction::TopDown),
                            |ui| {
                                ui.add(egui::Spinner::new().size(32.0).color(pal.accent_blue));
                            },
                        );
                    }
                });

            ui.add_space(12.0);
            let rem_prefix = tr(&lang, "Còn");
            let (pill_bg, pill_stroke, pill_fg, pill_text) = if remaining == 0 {
                (
                    pal.input_bg,
                    pal.border,
                    pal.text_secondary,
                    tr(&lang, "Đang làm mới mã QR...").to_string(),
                )
            } else if is_expiring {
                (
                    pal.danger_banner_bg,
                    pal.danger_red,
                    pal.danger_red,
                    format!("{rem_prefix} {}", format_countdown_mm_ss(remaining)),
                )
            } else {
                (
                    pal.input_bg,
                    pal.border,
                    pal.text_secondary,
                    format!("{rem_prefix} {}", format_countdown_mm_ss(remaining)),
                )
            };

            Frame::new()
                .fill(pill_bg)
                .corner_radius(CornerRadius::same(14))
                .inner_margin(Margin::symmetric(14, 5))
                .stroke(Stroke::new(1.0, pill_stroke))
                .show(ui, |ui| {
                    ui.add(Label::new(theme::semibold(pill_text, 12.5, pill_fg)).extend());
                });

            ui.add_space(12.0);
            draw_qr_guide(ui, pal, inner_w, &lang);

            ui.add_space(12.0);
            if secondary_button(ui, pal, tr(&lang, "Làm mới mã QR")).clicked() {
                runtime.send(UiCommand::RestartQrLogin);
            }
        }
        AuthPhase::QrScanned {
            display_name,
            avatar_url,
        } => {
            ui.add_space(10.0);
            let name_shown = if display_name.trim().is_empty() {
                tr(&lang, "Tài khoản Zalo").to_string()
            } else {
                display_name.clone()
            };
            let _ = avatar::draw_avatar_on(
                ui,
                state,
                runtime,
                pal,
                avatar_url,
                &name_shown,
                76.0,
                false,
                false,
                pal.card_bg,
            );
            ui.add_space(12.0);
            ui.label(theme::semibold(&name_shown, 17.0, pal.text_primary));
            ui.add_space(10.0);
            let scan_row_h = (42.0 * theme::current_font_scale().max(1.0)).round();
            ui.allocate_ui_with_layout(
                Vec2::new(inner_w, scan_row_h),
                Layout::left_to_right(Align::Center),
                |ui| {
                    ui.spacing_mut().item_spacing.x = 8.0;
                    ui.add(egui::Spinner::new().size(15.0).color(pal.accent_blue));
                    ui.add(
                        egui::Label::new(
                            RichText::new(tr(
                                &lang,
                                "Đã quét mã QR — Vui lòng xác nhận trên điện thoại",
                            ))
                            .size(theme::scaled_size(13.0))
                            .color(pal.text_secondary),
                        )
                        .wrap(),
                    );
                },
            );
            ui.add_space(18.0);
            if secondary_button(ui, pal, tr(&lang, "Quay lại mã QR")).clicked() {
                runtime.send(UiCommand::RestartQrLogin);
            }
            ui.add_space(6.0);
        }
        AuthPhase::QrExpired => {
            draw_qr_status_box(
                ui,
                pal,
                inner_w,
                tr(&lang, "Mã QR đã hết hạn"),
                tr(&lang, "Vui lòng lấy mã mới để tiếp tục đăng nhập."),
            );
            ui.add_space(16.0);
            if primary_button(ui, pal, tr(&lang, "Lấy mã QR mới")).clicked() {
                runtime.send(UiCommand::RestartQrLogin);
            }
            ui.add_space(10.0);
        }
        AuthPhase::QrDeclined => {
            draw_qr_status_box(
                ui,
                pal,
                inner_w,
                tr(&lang, "Đăng nhập bị từ chối"),
                tr(&lang, "Bạn đã từ chối yêu cầu đăng nhập trên điện thoại."),
            );
            ui.add_space(16.0);
            if primary_button(ui, pal, tr(&lang, "Lấy mã QR mới")).clicked() {
                runtime.send(UiCommand::RestartQrLogin);
            }
            ui.add_space(10.0);
        }
        AuthPhase::QrRateLimited {
            retry_until_ms,
            message,
        } => {
            let now_ms = chrono::Utc::now().timestamp_millis();
            let remaining = rate_limit_remaining_secs(*retry_until_ms, now_ms);
            if remaining > 0 {
                ui.ctx()
                    .request_repaint_after(Duration::from_millis(REPAINT_TICK_MS));
            }
            let detail = if message.trim().is_empty() {
                tr(
                    &lang,
                    "Bạn thao tác quá nhanh. Vui lòng chờ giây lát trước khi tạo mã mới.",
                )
            } else {
                tr(&lang, message.trim())
            };
            Frame::new()
                .fill(pal.danger_banner_bg)
                .corner_radius(CornerRadius::same(10))
                .inner_margin(Margin::symmetric(14, 12))
                .stroke(Stroke::new(1.0, pal.danger_red.gamma_multiply(0.35)))
                .show(ui, |ui| {
                    let box_w = (inner_w - 28.0).max(160.0);
                    ui.set_width(box_w);
                    ui.allocate_ui_with_layout(
                        Vec2::new(box_w, 0.0),
                        Layout::top_down(Align::Center),
                        |ui| {
                            ui.label(theme::semibold(
                                tr(&lang, "Thao tác quá nhanh"),
                                14.0,
                                pal.danger_red,
                            ));
                            ui.add_space(6.0);
                            ui.add(
                                egui::Label::new(
                                    RichText::new(detail)
                                        .size(theme::scaled_size(12.5))
                                        .color(pal.text_primary),
                                )
                                .wrap(),
                            );
                            if remaining > 0 {
                                ui.add_space(8.0);
                                ui.label(theme::semibold(
                                    format!("{} {remaining}s", tr(&lang, "Thử lại sau")),
                                    13.0,
                                    pal.danger_red,
                                ));
                            }
                        },
                    );
                });

            ui.add_space(16.0);
            let retry_label = if remaining > 0 {
                format!("{} ({remaining}s)", tr(&lang, "Thử lại mã QR"))
            } else {
                tr(&lang, "Thử lại mã QR").to_string()
            };
            if full_primary_button(ui, pal, inner_w, &retry_label, remaining == 0).clicked() {
                runtime.send(UiCommand::RestartQrLogin);
            }
            ui.add_space(10.0);
            if full_secondary_button(ui, pal, inner_w, tr(&lang, "Đăng nhập với số điện thoại"))
                .clicked()
            {
                switch_login_method(state, runtime, LoginMethod::PhonePassword);
            }
            ui.add_space(6.0);
        }
        AuthPhase::Error(msg) => {
            let err_text = if msg.trim().is_empty() {
                tr(&lang, "Đã xảy ra lỗi khi tạo mã QR. Vui lòng thử lại.")
            } else {
                tr(&lang, msg.trim())
            };
            draw_error_banner(ui, pal, inner_w, err_text);
            ui.add_space(16.0);
            if primary_button(ui, pal, tr(&lang, "Thử lại")).clicked() {
                runtime.send(UiCommand::RestartQrLogin);
            }
            ui.add_space(10.0);
        }
        AuthPhase::Initializing
        | AuthPhase::ConnectingSession
        | AuthPhase::RestoreNetworkError(_)
        | AuthPhase::Authenticated => {}
    }
}

fn draw_qr_status_box(
    ui: &mut egui::Ui,
    pal: &ZaloPalette,
    inner_w: f32,
    title: &str,
    subtitle: &str,
) {
    Frame::new()
        .fill(pal.input_bg)
        .corner_radius(CornerRadius::same(10))
        .inner_margin(Margin::symmetric(14, 14))
        .stroke(Stroke::new(1.0, pal.border))
        .show(ui, |ui| {
            let box_w = (inner_w - 28.0).max(160.0);
            ui.set_width(box_w);
            ui.allocate_ui_with_layout(
                Vec2::new(box_w, 0.0),
                Layout::top_down(Align::Center),
                |ui| {
                    ui.label(theme::semibold(title, 15.0, pal.text_primary));
                    ui.add_space(6.0);
                    ui.add(
                        egui::Label::new(
                            RichText::new(subtitle)
                                .size(theme::scaled_size(12.5))
                                .color(pal.text_secondary),
                        )
                        .wrap(),
                    );
                },
            );
        });
}

fn draw_qr_guide(ui: &mut egui::Ui, pal: &ZaloPalette, inner_w: f32, lang: &str) {
    let steps = [
        tr(lang, "1. Mở ứng dụng Zalo trên điện thoại"),
        tr(lang, "2. Chọn biểu tượng Quét mã QR"),
        tr(lang, "3. Hướng camera vào mã QR để đăng nhập"),
    ];
    Frame::new()
        .fill(pal.input_bg)
        .corner_radius(CornerRadius::same(10))
        .inner_margin(Margin::symmetric(14, 10))
        .stroke(Stroke::new(1.0, pal.border))
        .show(ui, |ui| {
            let guide_w = (inner_w - 28.0).max(160.0);
            ui.set_width(guide_w);
            ui.allocate_ui_with_layout(
                Vec2::new(guide_w, 0.0),
                Layout::top_down(Align::LEFT),
                |ui| {
                    ui.spacing_mut().item_spacing.y = 4.0;
                    for step in steps {
                        ui.add(
                            egui::Label::new(
                                RichText::new(step)
                                    .size(theme::scaled_size(12.5))
                                    .color(pal.text_secondary),
                            )
                            .selectable(false)
                            .wrap(),
                        );
                    }
                },
            );
        });
}

fn handle_security_question_gate(
    ui: &mut egui::Ui,
    state: &mut AppState,
    runtime: &RuntimeHandle,
    pal: &ZaloPalette,
    inner_w: f32,
    now_ms: i64,
) -> bool {
    if state.password_login.security_question.is_none() {
        return false;
    }
    if state.password_login.question_received_ms <= 0 {
        state.password_login.question_received_ms = now_ms;
    }
    let remaining =
        security_question_remaining_secs(state.password_login.question_received_ms, now_ms);
    if remaining == 0 {
        state.password_login.security_question = None;
        state.password_login.selected_answers.clear();
        state.password_login.submitting = false;
        state.password_login.captcha_text.clear();
        state.password_login.captcha_loading = true;
        state.password_login.error_message = Some(
            tr(
                &state.settings.ui_language,
                "Phiên xác minh đã hết hạn. Vui lòng thử lại.",
            )
            .into(),
        );
        runtime.send(UiCommand::RefreshLoginCaptcha);
        false
    } else {
        ui.ctx()
            .request_repaint_after(Duration::from_millis(REPAINT_TICK_MS));
        draw_security_question(ui, state, runtime, pal, inner_w, remaining);
        true
    }
}

fn draw_phone_and_country_row(
    ui: &mut egui::Ui,
    state: &mut AppState,
    runtime: &RuntimeHandle,
    pal: &ZaloPalette,
    inner_w: f32,
    row_h: f32,
) {
    let lang = state.settings.ui_language.clone();
    ui.allocate_ui_with_layout(
        Vec2::new(inner_w, row_h),
        Layout::left_to_right(Align::Center),
        |ui| {
            ui.spacing_mut().item_spacing.x = 8.0;
            let country_btn_w = 108.0;
            if draw_country_selector_button(ui, state, pal, country_btn_w, row_h).clicked() {
                state.password_login.country_dropdown_open =
                    !state.password_login.country_dropdown_open;
                if state.password_login.country_dropdown_open
                    && state.password_login.all_countries.is_empty()
                {
                    let req_id = Id::unique("login_support_countries_requested");
                    let already_requested =
                        ui.ctx().data(|d| d.get_temp::<bool>(req_id).unwrap_or(false));
                    if !already_requested {
                        ui.ctx().data_mut(|d| d.insert_temp(req_id, true));
                        runtime.send(UiCommand::LoadSupportCountries);
                    }
                }
            }

            let phone_w = (inner_w - country_btn_w - 8.0).max(120.0);
            ui.add_sized(
                Vec2::new(phone_w, row_h),
                TextEdit::singleline(&mut state.password_login.phone)
                    .id(Id::unique("login_phone_input"))
                    .hint_text(tr(&lang, "Số điện thoại"))
                    .margin(Margin::symmetric(10, 8)),
            );
        },
    );

    if state.password_login.country_dropdown_open {
        ui.add_space(6.0);
        draw_country_picker(ui, state, runtime, pal, inner_w);
    }
}

#[allow(clippy::too_many_arguments)]
fn draw_password_field_row(
    ui: &mut egui::Ui,
    value: &mut String,
    show_password: &mut bool,
    id_salt: &str,
    hint: &str,
    lang: &str,
    pal: &ZaloPalette,
    inner_w: f32,
    row_h: f32,
) -> bool {
    let mut enter_pressed = false;
    ui.allocate_ui_with_layout(
        Vec2::new(inner_w, row_h),
        Layout::left_to_right(Align::Center),
        |ui| {
            ui.spacing_mut().item_spacing.x = 8.0;
            let eye_w = row_h;
            let pw_w = (inner_w - eye_w - 8.0).max(120.0);
            let pw_resp = ui.add_sized(
                Vec2::new(pw_w, row_h),
                TextEdit::singleline(value)
                    .id(Id::unique(id_salt))
                    .password(!*show_password)
                    .hint_text(hint)
                    .margin(Margin::symmetric(10, 8)),
            );
            if pw_resp.lost_focus() && ui.input(|i| i.key_pressed(Key::Enter)) {
                enter_pressed = true;
            }

            let (eye_icon, eye_tip) = if *show_password {
                (IconKind::EyeOff, tr(lang, "Ẩn mật khẩu"))
            } else {
                (IconKind::Eye, tr(lang, "Hiện mật khẩu"))
            };
            let eye_resp = icons::icon_button(
                ui,
                Vec2::splat(row_h),
                17.0,
                eye_icon,
                pal.text_secondary,
                pal.input_bg,
                pal.hover_bg,
                pal.selected_bg,
                *show_password,
                8.0,
                eye_tip,
            );
            eye_resp.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Button, true, eye_tip));
            if eye_resp.clicked() {
                *show_password = !*show_password;
            }
        },
    );
    enter_pressed
}

fn draw_captcha_section(
    ui: &mut egui::Ui,
    state: &mut AppState,
    runtime: &RuntimeHandle,
    pal: &ZaloPalette,
    inner_w: f32,
    row_h: f32,
    now_ms: i64,
) -> bool {
    let lang = state.settings.ui_language.clone();
    let captcha_h = 40.0_f32.max(row_h);
    let mut refresh_captcha = false;
    let mut enter_pressed = false;
    ui.allocate_ui_with_layout(
        Vec2::new(inner_w, captcha_h),
        Layout::left_to_right(Align::Center),
        |ui| {
            ui.spacing_mut().item_spacing.x = 8.0;
            let box_w = 136.0;
            let box_size = Vec2::new(box_w, captcha_h);
            let (cap_rect, cap_box_resp) = ui.allocate_exact_size(box_size, Sense::click());
            let cap_box_resp = cap_box_resp.on_hover_cursor(CursorIcon::PointingHand);
            if ui.is_rect_visible(cap_rect) {
                ui.painter().rect(
                    cap_rect,
                    CornerRadius::same(8),
                    Color32::WHITE,
                    Stroke::new(1.0, pal.border),
                    StrokeKind::Inside,
                );
                if state.password_login.captcha_loading {
                    let mut spin_ui = ui.new_child(
                        UiBuilder::new()
                            .max_rect(cap_rect)
                            .layout(Layout::centered_and_justified(egui::Direction::LeftToRight)),
                    );
                    spin_ui.add(egui::Spinner::new().size(18.0).color(pal.accent_blue));
                } else if let Some(tex) = &state.password_login.captcha_texture {
                    let img_rect = cap_rect.shrink(2.0);
                    egui::Image::new(tex)
                        .fit_to_exact_size(img_rect.size())
                        .corner_radius(CornerRadius::same(6))
                        .paint_at(ui, img_rect);
                } else {
                    ui.painter().text(
                        cap_rect.center(),
                        Align2::CENTER_CENTER,
                        tr(&lang, "Tải lại mã"),
                        FontId::proportional(theme::scaled_size(12.0)),
                        theme::LIGHT_PALETTE.text_secondary,
                    );
                }
            }
            if cap_box_resp.clicked() && !state.password_login.captcha_loading {
                refresh_captcha = true;
            }

            let refresh_tip = tr(&lang, "Tải lại mã xác thực");
            let refresh_btn_size = Vec2::splat(row_h);
            let refresh_resp = ui
                .add_enabled_ui(!state.password_login.captcha_loading, |ui| {
                    icons::icon_button(
                        ui,
                        refresh_btn_size,
                        16.0,
                        IconKind::Rotate,
                        pal.text_secondary,
                        pal.input_bg,
                        pal.hover_bg,
                        pal.selected_bg,
                        false,
                        8.0,
                        refresh_tip,
                    )
                })
                .inner;
            refresh_resp
                .widget_info(|| egui::WidgetInfo::labeled(egui::Role::Button, true, refresh_tip));
            if refresh_resp.clicked() {
                refresh_captcha = true;
            }

            let input_w = (inner_w - box_w - row_h - 16.0).max(80.0);
            let cap_resp = ui.add_sized(
                Vec2::new(input_w, row_h),
                TextEdit::singleline(&mut state.password_login.captcha_text)
                    .id(Id::unique("login_captcha_input"))
                    .hint_text(tr(&lang, "Mã xác thực"))
                    .margin(Margin::symmetric(10, 8)),
            );
            if cap_resp.lost_focus() && ui.input(|i| i.key_pressed(Key::Enter)) {
                enter_pressed = true;
            }
        },
    );

    if refresh_captcha {
        state.password_login.captcha_loading = true;
        state.password_login.captcha_text.clear();
        runtime.send(UiCommand::RefreshLoginCaptcha);
    }

    let expires_at_ms = state.password_login.captcha_expires_at_ms;
    if state.password_login.captcha_loading {
        ui.add_space(4.0);
        ui.allocate_ui_with_layout(
            Vec2::new(inner_w, 18.0),
            Layout::left_to_right(Align::Center),
            |ui| {
                ui.label(
                    RichText::new(tr(&lang, "Đang tải mã xác thực..."))
                        .size(theme::scaled_size(11.5))
                        .color(pal.text_muted),
                );
            },
        );
    } else if expires_at_ms > 0 {
        let cap_rem = captcha_remaining_secs(expires_at_ms, now_ms);
        ui.add_space(4.0);
        ui.allocate_ui_with_layout(
            Vec2::new(inner_w, 18.0),
            Layout::left_to_right(Align::Center),
            |ui| {
                if cap_rem > 0 {
                    ui.ctx()
                        .request_repaint_after(Duration::from_millis(REPAINT_TICK_MS));
                    let color = if cap_rem <= 15 {
                        pal.danger_red
                    } else {
                        pal.text_muted
                    };
                    ui.label(
                        RichText::new(format!("{} {cap_rem}s", tr(&lang, "Mã có hiệu lực trong")))
                            .size(theme::scaled_size(11.5))
                            .color(color),
                    );
                } else {
                    ui.label(
                        RichText::new(tr(&lang, "Mã xác thực đã hết hạn"))
                            .size(theme::scaled_size(11.5))
                            .color(pal.danger_red),
                    );
                }
            },
        );
    }
    enter_pressed
}

fn draw_password_login(
    ui: &mut egui::Ui,
    state: &mut AppState,
    runtime: &RuntimeHandle,
    pal: &ZaloPalette,
    inner_w: f32,
) {
    let now_ms = chrono::Utc::now().timestamp_millis();
    if handle_security_question_gate(ui, state, runtime, pal, inner_w, now_ms) {
        return;
    }

    let lang = state.settings.ui_language.clone();
    let row_h = (36.0 * theme::current_font_scale().max(1.0)).round();
    let mut submit_requested = false;

    draw_phone_and_country_row(ui, state, runtime, pal, inner_w, row_h);

    ui.add_space(10.0);
    if draw_password_field_row(
        ui,
        &mut state.password_login.password,
        &mut state.password_login.show_password,
        "login_password_input",
        tr(&lang, "Mật khẩu"),
        &lang,
        pal,
        inner_w,
        row_h,
    ) {
        submit_requested = true;
    }

    ui.add_space(10.0);
    if draw_captcha_section(ui, state, runtime, pal, inner_w, row_h, now_ms) {
        submit_requested = true;
    }

    if let Some(err) = state.password_login.error_message.as_deref()
        && !err.trim().is_empty()
    {
        ui.add_space(10.0);
        draw_error_banner(ui, pal, inner_w, tr(&lang, err));
    }

    ui.add_space(14.0);
    let submit_label = if state.password_login.submitting {
        tr(&lang, "Đang đăng nhập...")
    } else {
        tr(&lang, "Đăng nhập")
    };
    let btn_clicked = full_primary_button(
        ui,
        pal,
        inner_w,
        submit_label,
        !state.password_login.submitting,
    )
    .clicked();

    if (btn_clicked || submit_requested) && !state.password_login.submitting {
        try_submit_password_login(state, runtime, now_ms);
    }

    ui.add_space(10.0);
    if ui
        .add(
            egui::Button::new(
                RichText::new(tr(&lang, "Quên mật khẩu?"))
                    .size(theme::scaled_size(12.5))
                    .color(pal.accent_blue),
            )
            .frame(false),
        )
        .on_hover_cursor(CursorIcon::PointingHand)
        .clicked()
    {
        switch_login_method(state, runtime, LoginMethod::ResetPassword);
    }
}

fn try_submit_password_login(state: &mut AppState, runtime: &RuntimeHandle, now_ms: i64) {
    let lang = state.settings.ui_language.clone();
    if let Err(msg) = validate_password_login_inputs(
        &lang,
        &state.password_login.phone,
        &state.password_login.password,
        &state.password_login.captcha_text,
        &state.password_login.captcha_token,
    ) {
        state.password_login.error_message = Some(msg.to_string());
        return;
    }

    if is_captcha_expired(state.password_login.captcha_expires_at_ms, now_ms) {
        state.password_login.error_message =
            Some(tr(&lang, "Mã xác thực đã hết hạn. Vui lòng nhập mã mới.").to_string());
        state.password_login.captcha_text.clear();
        state.password_login.captcha_loading = true;
        runtime.send(UiCommand::RefreshLoginCaptcha);
        return;
    }

    state.password_login.submitting = true;
    state.password_login.error_message = None;
    state.password_login.country_dropdown_open = false;

    runtime.send(UiCommand::SubmitPasswordLogin {
        phone: state.password_login.phone.trim().to_string(),
        iso_country_code: state.password_login.country_iso.clone(),
        password: state.password_login.password.clone(),
        captcha_token: state.password_login.captcha_token.clone(),
        captcha_answer: state.password_login.captcha_text.trim().to_string(),
    });
}

fn draw_enterprise_login(
    ui: &mut egui::Ui,
    state: &mut AppState,
    runtime: &RuntimeHandle,
    pal: &ZaloPalette,
    inner_w: f32,
) {
    let now_ms = chrono::Utc::now().timestamp_millis();
    if handle_security_question_gate(ui, state, runtime, pal, inner_w, now_ms) {
        return;
    }

    let lang = state.settings.ui_language.clone();
    let row_h = (36.0 * theme::current_font_scale().max(1.0)).round();
    let mut submit_requested = false;

    ui.add_sized(
        Vec2::new(inner_w, row_h),
        TextEdit::singleline(&mut state.password_login.enterprise_email)
            .id(Id::unique("login_enterprise_email"))
            .hint_text(tr(&lang, "Email doanh nghiệp"))
            .margin(Margin::symmetric(10, 8)),
    );

    ui.add_space(10.0);
    if draw_password_field_row(
        ui,
        &mut state.password_login.password,
        &mut state.password_login.show_password,
        "login_enterprise_password",
        tr(&lang, "Mật khẩu"),
        &lang,
        pal,
        inner_w,
        row_h,
    ) {
        submit_requested = true;
    }

    ui.add_space(10.0);
    if draw_captcha_section(ui, state, runtime, pal, inner_w, row_h, now_ms) {
        submit_requested = true;
    }

    if let Some(err) = state.password_login.error_message.as_deref()
        && !err.trim().is_empty()
    {
        ui.add_space(10.0);
        draw_error_banner(ui, pal, inner_w, tr(&lang, err));
    }

    ui.add_space(14.0);
    let submit_label = if state.password_login.submitting {
        tr(&lang, "Đang đăng nhập...")
    } else {
        tr(&lang, "Đăng nhập")
    };
    let btn_clicked = full_primary_button(
        ui,
        pal,
        inner_w,
        submit_label,
        !state.password_login.submitting,
    )
    .clicked();

    if (btn_clicked || submit_requested) && !state.password_login.submitting {
        try_submit_enterprise_login(state, runtime, now_ms);
    }
}

fn try_submit_enterprise_login(state: &mut AppState, runtime: &RuntimeHandle, now_ms: i64) {
    let lang = state.settings.ui_language.clone();
    if let Err(msg) = validate_enterprise_login_inputs(
        &lang,
        &state.password_login.enterprise_email,
        &state.password_login.password,
        &state.password_login.captcha_text,
        &state.password_login.captcha_token,
    ) {
        state.password_login.error_message = Some(msg.to_string());
        return;
    }

    if is_captcha_expired(state.password_login.captcha_expires_at_ms, now_ms) {
        state.password_login.error_message =
            Some(tr(&lang, "Mã xác thực đã hết hạn. Vui lòng nhập mã mới.").to_string());
        state.password_login.captcha_text.clear();
        state.password_login.captcha_loading = true;
        runtime.send(UiCommand::RefreshLoginCaptcha);
        return;
    }

    state.password_login.submitting = true;
    state.password_login.error_message = None;
    state.password_login.country_dropdown_open = false;

    runtime.send(UiCommand::LoginEnterprise {
        email: state.password_login.enterprise_email.trim().to_string(),
        password: state.password_login.password.clone(),
        captcha_token: state.password_login.captcha_token.clone(),
        captcha_answer: state.password_login.captcha_text.trim().to_string(),
    });
}

fn draw_otp_auth_flow(
    ui: &mut egui::Ui,
    state: &mut AppState,
    runtime: &RuntimeHandle,
    pal: &ZaloPalette,
    inner_w: f32,
    is_register: bool,
) {
    let now_ms = chrono::Utc::now().timestamp_millis();
    let step_3 = state.password_login.auth_otp_sent
        && (state.password_login.auth_otp_token.non_empty_str().is_some()
            || state.password_login.auth_otp_enk.non_empty_str().is_some());

    if step_3 && handle_security_question_gate(ui, state, runtime, pal, inner_w, now_ms) {
        return;
    }

    let lang = state.settings.ui_language.clone();
    let row_h = (36.0 * theme::current_font_scale().max(1.0)).round();
    let step_label = if !state.password_login.auth_otp_sent {
        tr(&lang, "Bước 1/3: Nhập số điện thoại")
    } else if !step_3 {
        tr(&lang, "Bước 2/3: Xác nhận mã OTP")
    } else {
        tr(&lang, "Bước 3/3: Thiết lập mật khẩu mới")
    };
    ui.allocate_ui_with_layout(
        Vec2::new(inner_w, 20.0),
        Layout::left_to_right(Align::Center),
        |ui| {
            ui.label(theme::semibold(step_label, 12.5, pal.text_secondary));
        },
    );
    ui.add_space(8.0);

    if !state.password_login.auth_otp_sent {
        draw_phone_and_country_row(ui, state, runtime, pal, inner_w, row_h);
        ui.add_space(10.0);
        let enter_hit = draw_captcha_section(ui, state, runtime, pal, inner_w, row_h, now_ms);

        if let Some(status) = state.password_login.auth_otp_status.non_empty_str() {
            ui.add_space(8.0);
            draw_info_banner(ui, pal, inner_w, tr(&lang, status));
        }
        if let Some(err) = state.password_login.error_message.as_deref()
            && !err.trim().is_empty()
        {
            ui.add_space(10.0);
            draw_error_banner(ui, pal, inner_w, tr(&lang, err));
        }

        ui.add_space(14.0);
        let btn_lbl = if state.password_login.submitting {
            tr(&lang, "Đang gửi OTP...")
        } else {
            tr(&lang, "Gửi mã OTP")
        };
        let clicked =
            full_primary_button(ui, pal, inner_w, btn_lbl, !state.password_login.submitting)
                .clicked();
        if (clicked || enter_hit) && !state.password_login.submitting {
            if state.password_login.phone.trim().is_empty() {
                state.password_login.error_message =
                    Some(tr(&lang, "Vui lòng nhập số điện thoại.").to_string());
            } else if !state.password_login.captcha_text.trim().is_empty()
                && is_captcha_expired(state.password_login.captcha_expires_at_ms, now_ms)
            {
                state.password_login.error_message =
                    Some(tr(&lang, "Mã xác thực đã hết hạn. Vui lòng nhập mã mới.").to_string());
                state.password_login.captcha_text.clear();
                state.password_login.captcha_loading = true;
                runtime.send(UiCommand::RefreshLoginCaptcha);
            } else {
                state.password_login.submitting = true;
                state.password_login.error_message = None;
                state.password_login.country_dropdown_open = false;
                let tok = state.password_login.captcha_token.trim();
                let ans = state.password_login.captcha_text.trim();
                runtime.send(UiCommand::RequestAuthOtp {
                    phone: state.password_login.phone.trim().to_string(),
                    iso_code: state.password_login.country_iso.clone(),
                    is_register,
                    captcha_token: (!tok.is_empty()).then(|| tok.to_string()),
                    captcha_answer: (!ans.is_empty()).then(|| ans.to_string()),
                });
            }
        }
    } else if !step_3 {
        ui.allocate_ui_with_layout(
            Vec2::new(inner_w, 24.0),
            Layout::left_to_right(Align::Center),
            |ui| {
                let phone_disp = format!(
                    "+{} {}",
                    state.password_login.country_code,
                    state.password_login.phone.trim()
                );
                ui.label(
                    RichText::new(phone_disp)
                        .size(theme::scaled_size(12.5))
                        .color(pal.text_primary),
                );
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    if ui
                        .add(
                            egui::Button::new(
                                RichText::new(tr(&lang, "Đổi số"))
                                    .size(theme::scaled_size(12.0))
                                    .color(pal.accent_blue),
                            )
                            .frame(false),
                        )
                        .on_hover_cursor(CursorIcon::PointingHand)
                        .clicked()
                    {
                        reset_otp_flow_state(state);
                        state.password_login.error_message = None;
                        state.password_login.submitting = false;
                    }
                });
            },
        );
        ui.add_space(6.0);

        let otp_resp = ui.add_sized(
            Vec2::new(inner_w, row_h),
            TextEdit::singleline(&mut state.password_login.auth_otp_code)
                .id(Id::unique("login_otp_code_input"))
                .hint_text(tr(&lang, "Mã OTP (6 chữ số)"))
                .char_limit(8)
                .margin(Margin::symmetric(10, 8)),
        );
        let enter_hit = otp_resp.lost_focus() && ui.input(|i| i.key_pressed(Key::Enter));

        if let Some(status) = state.password_login.auth_otp_status.non_empty_str() {
            ui.add_space(8.0);
            draw_info_banner(ui, pal, inner_w, tr(&lang, status));
        }
        if let Some(err) = state.password_login.error_message.as_deref()
            && !err.trim().is_empty()
        {
            ui.add_space(10.0);
            draw_error_banner(ui, pal, inner_w, tr(&lang, err));
        }

        ui.add_space(14.0);
        let btn_lbl = if state.password_login.submitting {
            tr(&lang, "Đang xác nhận...")
        } else {
            tr(&lang, "Xác nhận OTP")
        };
        let clicked =
            full_primary_button(ui, pal, inner_w, btn_lbl, !state.password_login.submitting)
                .clicked();
        if (clicked || enter_hit) && !state.password_login.submitting {
            let otp = state.password_login.auth_otp_code.trim().to_string();
            if otp.is_empty() {
                state.password_login.error_message =
                    Some(tr(&lang, "Vui lòng nhập mã OTP.").to_string());
            } else {
                state.password_login.submitting = true;
                state.password_login.error_message = None;
                runtime.send(UiCommand::VerifyAuthOtp {
                    phone: state.password_login.phone.trim().to_string(),
                    iso_code: state.password_login.country_iso.clone(),
                    otp_code: otp,
                    is_register,
                });
            }
        }

        ui.add_space(8.0);
        if full_secondary_button(ui, pal, inner_w, tr(&lang, "Gửi lại mã OTP")).clicked()
            && !state.password_login.submitting
        {
            state.password_login.submitting = true;
            state.password_login.error_message = None;
            let tok = state.password_login.captcha_token.trim();
            let ans = state.password_login.captcha_text.trim();
            runtime.send(UiCommand::RequestAuthOtp {
                phone: state.password_login.phone.trim().to_string(),
                iso_code: state.password_login.country_iso.clone(),
                is_register,
                captcha_token: (!tok.is_empty()).then(|| tok.to_string()),
                captcha_answer: (!ans.is_empty()).then(|| ans.to_string()),
            });
        }
    } else {
        let mut enter_hit = draw_password_field_row(
            ui,
            &mut state.password_login.auth_new_password,
            &mut state.password_login.show_password,
            "login_otp_new_password",
            tr(&lang, "Mật khẩu mới"),
            &lang,
            pal,
            inner_w,
            row_h,
        );
        ui.add_space(10.0);
        if draw_password_field_row(
            ui,
            &mut state.password_login.auth_confirm_password,
            &mut state.password_login.show_password,
            "login_otp_confirm_password",
            tr(&lang, "Xác nhận mật khẩu"),
            &lang,
            pal,
            inner_w,
            row_h,
        ) {
            enter_hit = true;
        }

        if let Some(status) = state.password_login.auth_otp_status.non_empty_str() {
            ui.add_space(8.0);
            draw_info_banner(ui, pal, inner_w, tr(&lang, status));
        }
        if let Some(err) = state.password_login.error_message.as_deref()
            && !err.trim().is_empty()
        {
            ui.add_space(10.0);
            draw_error_banner(ui, pal, inner_w, tr(&lang, err));
        }

        ui.add_space(14.0);
        let btn_lbl = if state.password_login.submitting {
            tr(&lang, "Đang xử lý...")
        } else {
            tr(&lang, "Hoàn tất")
        };
        let clicked =
            full_primary_button(ui, pal, inner_w, btn_lbl, !state.password_login.submitting)
                .clicked();
        if (clicked || enter_hit) && !state.password_login.submitting {
            let new_pw = state.password_login.auth_new_password.as_str();
            let confirm_pw = state.password_login.auth_confirm_password.as_str();
            if new_pw.is_empty() {
                state.password_login.error_message =
                    Some(tr(&lang, "Vui lòng nhập mật khẩu mới.").to_string());
            } else if new_pw != confirm_pw {
                state.password_login.error_message =
                    Some(tr(&lang, "Mật khẩu xác nhận không khớp.").to_string());
            } else {
                state.password_login.submitting = true;
                state.password_login.error_message = None;
                runtime.send(UiCommand::CompletePasswordResetOrRegister {
                    phone: state.password_login.phone.trim().to_string(),
                    iso_code: state.password_login.country_iso.clone(),
                    password: state.password_login.auth_new_password.clone(),
                    enk: state.password_login.auth_otp_enk.clone(),
                    token: state.password_login.auth_otp_token.clone(),
                    is_register,
                });
            }
        }
    }

    if !is_register {
        ui.add_space(10.0);
        ui.horizontal_wrapped(|ui| {
            ui.spacing_mut().item_spacing.x = 12.0;
            if ui
                .add(
                    egui::Button::new(
                        RichText::new(tr(&lang, "Quay lại đăng nhập"))
                            .size(theme::scaled_size(12.5))
                            .color(pal.accent_blue),
                    )
                    .frame(false),
                )
                .on_hover_cursor(CursorIcon::PointingHand)
                .clicked()
            {
                switch_login_method(state, runtime, LoginMethod::PhonePassword);
            }
            if ui
                .add(
                    egui::Button::new(
                        RichText::new(tr(&lang, "Mở trên trình duyệt"))
                            .size(theme::scaled_size(12.0))
                            .color(pal.text_secondary),
                    )
                    .frame(false),
                )
                .on_hover_cursor(CursorIcon::PointingHand)
                .clicked()
            {
                ui.ctx()
                    .open_url(OpenUrl::new_tab("https://id.zalo.me/account/forgotpassword"));
            }
        });
    }
}

fn draw_info_banner(ui: &mut egui::Ui, pal: &ZaloPalette, inner_w: f32, msg: &str) {
    Frame::new()
        .fill(pal.selected_bg)
        .corner_radius(CornerRadius::same(8))
        .inner_margin(Margin::symmetric(12, 8))
        .stroke(Stroke::new(1.0, pal.accent_blue.gamma_multiply(0.35)))
        .show(ui, |ui| {
            let box_w = (inner_w - 24.0).max(140.0);
            ui.set_width(box_w);
            ui.allocate_ui_with_layout(
                Vec2::new(box_w, 0.0),
                Layout::top_down(Align::LEFT),
                |ui| {
                    ui.add(
                        egui::Label::new(
                            RichText::new(msg)
                                .size(theme::scaled_size(12.5))
                                .color(pal.accent_blue),
                        )
                        .wrap(),
                    );
                },
            );
        });
}

fn draw_country_selector_button(
    ui: &mut egui::Ui,
    state: &AppState,
    pal: &ZaloPalette,
    width: f32,
    height: f32,
) -> egui::Response {
    let (rect, resp) = ui.allocate_exact_size(Vec2::new(width, height), Sense::click());
    let resp = resp.on_hover_cursor(CursorIcon::PointingHand);
    if ui.is_rect_visible(rect) {
        let open = state.password_login.country_dropdown_open;
        let fill = if open {
            pal.selected_bg
        } else if resp.hovered() {
            pal.hover_bg
        } else {
            pal.input_bg
        };
        let stroke = if open || resp.hovered() {
            Stroke::new(1.0, pal.accent_blue)
        } else {
            Stroke::new(1.0, pal.control_border)
        };
        ui.painter()
            .rect(rect, CornerRadius::same(8), fill, stroke, StrokeKind::Inside);

        let inner = rect.shrink2(Vec2::new(8.0, 0.0));
        let mut btn_ui = ui.new_child(
            UiBuilder::new()
                .max_rect(inner)
                .layout(Layout::right_to_left(Align::Center)),
        );
        let (chev_rect, _) = btn_ui.allocate_exact_size(Vec2::splat(14.0), Sense::hover());
        icons::paint_icon(
            btn_ui.painter(),
            chev_rect.center(),
            12.0,
            IconKind::ChevronDown,
            pal.text_secondary,
        );
        let label_w = btn_ui.available_width().max(40.0);
        btn_ui.allocate_ui_with_layout(
            Vec2::new(label_w, height),
            Layout::left_to_right(Align::Center),
            |ui| {
                let code_text = format!(
                    "+{} ({})",
                    state.password_login.country_code, state.password_login.country_iso
                );
                ui.add(
                    Label::new(theme::semibold(code_text, 12.5, pal.text_primary))
                        .selectable(false)
                        .truncate(),
                );
            },
        );
    }
    resp
}

fn draw_country_picker(
    ui: &mut egui::Ui,
    state: &mut AppState,
    runtime: &RuntimeHandle,
    pal: &ZaloPalette,
    inner_w: f32,
) {
    let req_id = Id::unique("login_support_countries_requested");
    if state.password_login.all_countries.is_empty() {
        let already = ui.ctx().data(|d| d.get_temp::<bool>(req_id).unwrap_or(false));
        if !already {
            ui.ctx().data_mut(|d| d.insert_temp(req_id, true));
            runtime.send(UiCommand::LoadSupportCountries);
        }
    } else {
        ui.ctx().data_mut(|d| d.remove::<bool>(req_id));
    }

    let lang = state.settings.ui_language.clone();
    Frame::new()
        .fill(pal.input_bg)
        .corner_radius(CornerRadius::same(10))
        .inner_margin(Margin::same(8))
        .stroke(Stroke::new(1.0, pal.border))
        .show(ui, |ui| {
            let picker_w = (inner_w - 16.0).max(180.0);
            ui.set_width(picker_w);

            let search_h = 30.0;
            ui.allocate_ui_with_layout(
                Vec2::new(picker_w, search_h),
                Layout::left_to_right(Align::Center),
                |ui| {
                    ui.spacing_mut().item_spacing.x = 6.0;
                    let has_query = !state.password_login.country_search.is_empty();
                    let clear_w = if has_query { 28.0 } else { 0.0 };
                    let gap = if has_query { 6.0 } else { 0.0 };
                    let field_w = (picker_w - clear_w - gap).max(100.0);
                    ui.add_sized(
                        Vec2::new(field_w, search_h),
                        TextEdit::singleline(&mut state.password_login.country_search)
                            .id(Id::unique("login_country_search"))
                            .hint_text(tr(&lang, "Tìm quốc gia hoặc mã vùng..."))
                            .margin(Margin::symmetric(8, 6)),
                    );
                    if has_query
                        && icons::icon_button(
                            ui,
                            Vec2::splat(28.0),
                            13.0,
                            IconKind::Close,
                            pal.text_secondary,
                            pal.card_bg,
                            pal.hover_bg,
                            pal.selected_bg,
                            false,
                            6.0,
                            tr(&lang, "Xóa tìm kiếm"),
                        )
                        .clicked()
                    {
                        state.password_login.country_search.clear();
                    }
                },
            );

            ui.add_space(6.0);
            let (often_refs, all_refs) = filter_countries(
                &state.password_login.often_countries,
                &state.password_login.all_countries,
                &state.password_login.country_search,
            );
            let often_list: Vec<SupportCountry> = often_refs.into_iter().cloned().collect();
            let all_list: Vec<SupportCountry> = all_refs.into_iter().cloned().collect();
            let selected_iso = state.password_login.country_iso.clone();
            let selected_code = state.password_login.country_code.clone();
            let mut chosen: Option<SupportCountry> = None;

            ScrollArea::vertical()
                .id_salt("login_country_picker_scroll")
                .max_height(180.0)
                .auto_shrink([false, true])
                .show(ui, |ui| {
                    let list_w = ui.available_width().max(140.0);
                    if !often_list.is_empty() {
                        draw_country_section_header(ui, pal, list_w, tr(&lang, "Phổ biến"));
                        for country in &often_list {
                            let is_sel = country
                                .iso_country_code
                                .eq_ignore_ascii_case(&selected_iso)
                                && country.country_code == selected_code;
                            if draw_country_row(ui, pal, list_w, country, is_sel).clicked() {
                                chosen = Some(country.clone());
                            }
                        }
                        if !all_list.is_empty() {
                            ui.add_space(4.0);
                            draw_country_section_header(
                                ui,
                                pal,
                                list_w,
                                tr(&lang, "Tất cả quốc gia"),
                            );
                        }
                    }

                    for country in &all_list {
                        let is_sel = country.iso_country_code.eq_ignore_ascii_case(&selected_iso)
                            && country.country_code == selected_code;
                        if draw_country_row(ui, pal, list_w, country, is_sel).clicked() {
                            chosen = Some(country.clone());
                        }
                    }

                    if often_list.is_empty() && all_list.is_empty() {
                        ui.add_space(8.0);
                        ui.label(
                            RichText::new(tr(&lang, "Không tìm thấy quốc gia phù hợp."))
                                .size(theme::scaled_size(12.5))
                                .color(pal.text_muted),
                        );
                        ui.add_space(8.0);
                    }
                });

            if let Some(country) = chosen {
                state.password_login.country_iso = country.iso_country_code;
                state.password_login.country_code = country.country_code;
                state.password_login.country_dropdown_open = false;
                state.password_login.country_search.clear();
            }
        });
}

fn draw_country_section_header(ui: &mut egui::Ui, pal: &ZaloPalette, width: f32, title: &str) {
    ui.allocate_ui_with_layout(
        Vec2::new(width, 20.0),
        Layout::left_to_right(Align::Center),
        |ui| {
            ui.add_space(6.0);
            ui.label(theme::semibold(title, 11.0, pal.text_muted));
        },
    );
}

fn draw_country_row(
    ui: &mut egui::Ui,
    pal: &ZaloPalette,
    width: f32,
    country: &SupportCountry,
    selected: bool,
) -> egui::Response {
    let row_h = 30.0;
    let (rect, resp) = ui.allocate_exact_size(Vec2::new(width, row_h), Sense::click());
    let resp = resp.on_hover_cursor(CursorIcon::PointingHand);
    if ui.is_rect_visible(rect) {
        let bg = if selected {
            pal.selected_bg
        } else if resp.hovered() {
            pal.hover_bg
        } else {
            Color32::TRANSPARENT
        };
        if bg != Color32::TRANSPARENT {
            ui.painter().rect_filled(rect, CornerRadius::same(6), bg);
        }

        let inner = rect.shrink2(Vec2::new(8.0, 0.0));
        let mut row_ui = ui.new_child(
            UiBuilder::new()
                .max_rect(inner)
                .layout(Layout::right_to_left(Align::Center)),
        );
        row_ui.add(
            Label::new(theme::semibold(
                format!("+{}", country.country_code),
                12.0,
                if selected {
                    pal.accent_blue
                } else {
                    pal.text_secondary
                },
            ))
            .selectable(false),
        );
        let left_w = row_ui.available_width().max(60.0);
        row_ui.allocate_ui_with_layout(
            Vec2::new(left_w, row_h),
            Layout::left_to_right(Align::Center),
            |ui| {
                let text = if country.iso_country_code.is_empty() {
                    country.country_name.clone()
                } else {
                    format!("{} ({})", country.country_name, country.iso_country_code)
                };
                ui.add(
                    Label::new(
                        RichText::new(text)
                            .size(theme::scaled_size(12.5))
                            .color(pal.text_primary),
                    )
                    .selectable(false)
                    .truncate(),
                );
            },
        );
    }
    resp
}

fn draw_security_question(
    ui: &mut egui::Ui,
    state: &mut AppState,
    runtime: &RuntimeHandle,
    pal: &ZaloPalette,
    inner_w: f32,
    remaining_secs: i64,
) {
    let Some(challenge) = state.password_login.security_question.clone() else {
        return;
    };
    let lang = state.settings.ui_language.clone();

    ui.allocate_ui_with_layout(
        Vec2::new(inner_w, 26.0),
        Layout::right_to_left(Align::Center),
        |ui| {
            let urgent = remaining_secs <= 10;
            let (pill_bg, pill_fg) = if urgent {
                (pal.danger_banner_bg, pal.danger_red)
            } else {
                (pal.input_bg, pal.text_secondary)
            };
            Frame::new()
                .fill(pill_bg)
                .corner_radius(CornerRadius::same(10))
                .inner_margin(Margin::symmetric(10, 3))
                .stroke(Stroke::new(
                    1.0,
                    if urgent { pal.danger_red } else { pal.border },
                ))
                .show(ui, |ui| {
                    ui.label(theme::semibold(
                        format!("{} {remaining_secs}s", tr(&lang, "Còn")),
                        11.5,
                        pill_fg,
                    ));
                });

            let left_w = ui.available_width().max(80.0);
            ui.allocate_ui_with_layout(
                Vec2::new(left_w, 26.0),
                Layout::left_to_right(Align::Center),
                |ui| {
                    ui.spacing_mut().item_spacing.x = 6.0;
                    let (ic_r, _) = ui.allocate_exact_size(Vec2::splat(16.0), Sense::hover());
                    icons::paint_icon(
                        ui.painter(),
                        ic_r.center(),
                        15.0,
                        IconKind::Shield,
                        pal.accent_blue,
                    );
                    ui.add(
                        Label::new(theme::semibold(
                            tr(&lang, "Xác minh đăng nhập"),
                            14.0,
                            pal.text_primary,
                        ))
                        .selectable(false)
                        .truncate(),
                    );
                },
            );
        },
    );

    ui.add_space(10.0);
    let question_text = if !challenge.title.trim().is_empty() {
        challenge.title.trim()
    } else if !challenge.message.trim().is_empty() {
        challenge.message.trim()
    } else {
        tr(&lang, "Vui lòng chọn thông tin xác minh tài khoản")
    };

    Frame::new()
        .fill(pal.input_bg)
        .corner_radius(CornerRadius::same(10))
        .inner_margin(Margin::symmetric(12, 10))
        .stroke(Stroke::new(1.0, pal.border))
        .show(ui, |ui| {
            let q_w = (inner_w - 24.0).max(160.0);
            ui.set_width(q_w);
            ui.allocate_ui_with_layout(
                Vec2::new(q_w, 0.0),
                Layout::top_down(Align::LEFT),
                |ui| {
                    ui.add(
                        egui::Label::new(
                            RichText::new(question_text)
                                .size(theme::scaled_size(13.0))
                                .color(pal.text_primary),
                        )
                        .wrap(),
                    );
                    ui.add_space(4.0);
                    let hint = if challenge.answer_type == 1 {
                        tr(&lang, "Có thể chọn nhiều đáp án")
                    } else {
                        tr(&lang, "Chọn một đáp án đúng")
                    };
                    ui.label(
                        RichText::new(hint)
                            .size(theme::scaled_size(11.5))
                            .color(pal.text_muted),
                    );
                },
            );
        });

    ui.add_space(10.0);
    let multi_select = challenge.answer_type == 1;
    ScrollArea::vertical()
        .id_salt("login_security_choices_scroll")
        .max_height(220.0)
        .auto_shrink([false, true])
        .show(ui, |ui| {
            let list_w = ui.available_width().max(160.0);
            ui.spacing_mut().item_spacing.y = 6.0;
            for choice in &challenge.choices {
                let choice_id = if choice.id.is_empty() {
                    choice.label.as_str()
                } else {
                    choice.id.as_str()
                };
                let label_text = if choice.label.is_empty() {
                    choice_id
                } else {
                    choice.label.as_str()
                };
                let selected = state
                    .password_login
                    .selected_answers
                    .iter()
                    .any(|id| id == choice_id);
                let row_h = 46.0;
                let (row_rect, resp) =
                    ui.allocate_exact_size(Vec2::new(list_w, row_h), Sense::click());
                let resp = resp.on_hover_cursor(CursorIcon::PointingHand);

                if ui.is_rect_visible(row_rect) {
                    let bg = if selected {
                        pal.selected_bg
                    } else if resp.hovered() {
                        pal.hover_bg
                    } else {
                        pal.input_bg
                    };
                    let stroke = if selected {
                        Stroke::new(1.2, pal.accent_blue)
                    } else {
                        Stroke::new(1.0, pal.border)
                    };
                    ui.painter().rect(
                        row_rect,
                        CornerRadius::same(8),
                        bg,
                        stroke,
                        StrokeKind::Inside,
                    );

                    let inner = row_rect.shrink2(Vec2::new(10.0, 4.0));
                    let mut row_ui = ui.new_child(
                        UiBuilder::new()
                            .max_rect(inner)
                            .layout(Layout::left_to_right(Align::Center)),
                    );
                    row_ui.spacing_mut().item_spacing.x = 10.0;

                    let (ind_rect, _) =
                        row_ui.allocate_exact_size(Vec2::splat(18.0), Sense::hover());
                    if multi_select {
                        let ind_fill = if selected {
                            pal.primary_btn_bg
                        } else {
                            pal.card_bg
                        };
                        let ind_stroke = if selected {
                            Stroke::NONE
                        } else {
                            Stroke::new(1.25, pal.control_border)
                        };
                        row_ui.painter().rect(
                            ind_rect,
                            CornerRadius::same(4),
                            ind_fill,
                            ind_stroke,
                            StrokeKind::Inside,
                        );
                        if selected {
                            icons::paint_icon(
                                row_ui.painter(),
                                ind_rect.center(),
                                12.0,
                                IconKind::Check,
                                Color32::WHITE,
                            );
                        }
                    } else {
                        row_ui.painter().circle(
                            ind_rect.center(),
                            8.0,
                            pal.card_bg,
                            Stroke::new(
                                if selected { 2.0 } else { 1.25 },
                                if selected {
                                    pal.primary_btn_bg
                                } else {
                                    pal.control_border
                                },
                            ),
                        );
                        if selected {
                            row_ui
                                .painter()
                                .circle_filled(ind_rect.center(), 4.5, pal.primary_btn_bg);
                        }
                    }

                    if !choice.avatar.trim().is_empty() {
                        let _ = avatar::draw_avatar_static_on(
                            &mut row_ui,
                            state,
                            runtime,
                            pal,
                            &choice.avatar,
                            label_text,
                            30.0,
                            false,
                            false,
                            bg,
                        );
                    }

                    row_ui.add(
                        Label::new(
                            RichText::new(label_text)
                                .size(theme::scaled_size(13.0))
                                .color(pal.text_primary),
                        )
                        .selectable(false)
                        .truncate(),
                    );
                }

                if resp.clicked() {
                    toggle_security_answer(
                        &mut state.password_login.selected_answers,
                        challenge.answer_type,
                        choice_id,
                    );
                }
            }
        });

    if let Some(err) = state.password_login.error_message.as_deref()
        && !err.trim().is_empty()
    {
        ui.add_space(10.0);
        draw_error_banner(ui, pal, inner_w, tr(&lang, err));
    }

    ui.add_space(14.0);
    let btn_h = 38.0;
    ui.allocate_ui_with_layout(
        Vec2::new(inner_w, btn_h),
        Layout::left_to_right(Align::Center),
        |ui| {
            ui.spacing_mut().item_spacing.x = 8.0;
            let back_w = 108.0;
            let confirm_w = (inner_w - back_w - 8.0).max(120.0);
            if ui
                .add(
                    egui::Button::new(
                        RichText::new(tr(&lang, "Quay lại"))
                            .size(theme::scaled_size(13.0))
                            .color(pal.text_primary),
                    )
                    .fill(pal.input_bg)
                    .stroke(Stroke::new(1.0, pal.border))
                    .corner_radius(CornerRadius::same(8))
                    .min_size(Vec2::new(back_w, btn_h)),
                )
                .on_hover_cursor(CursorIcon::PointingHand)
                .clicked()
            {
                state.password_login.security_question = None;
                state.password_login.selected_answers.clear();
                state.password_login.submitting = false;
                state.password_login.error_message = None;
                state.password_login.captcha_text.clear();
                state.password_login.captcha_loading = true;
                runtime.send(UiCommand::RefreshLoginCaptcha);
                return;
            }

            let can_confirm = !state.password_login.selected_answers.is_empty()
                && !state.password_login.submitting;
            let confirm_label = if state.password_login.submitting {
                tr(&lang, "Đang xác minh...")
            } else {
                tr(&lang, "Xác nhận")
            };
            let confirm_btn = egui::Button::new(theme::semibold(
                confirm_label,
                13.5,
                if can_confirm {
                    Color32::WHITE
                } else {
                    pal.text_muted
                },
            ))
            .fill(if can_confirm {
                pal.primary_btn_bg
            } else {
                pal.input_bg
            })
            .stroke(if can_confirm {
                Stroke::NONE
            } else {
                Stroke::new(1.0, pal.border)
            })
            .corner_radius(CornerRadius::same(8))
            .min_size(Vec2::new(confirm_w, btn_h));

            if theme::action_button(ui, can_confirm, confirm_btn).clicked() {
                state.password_login.submitting = true;
                state.password_login.error_message = None;
                let answers = state.password_login.selected_answers.clone();
                runtime.send(UiCommand::SubmitSecurityQuestion {
                    question_type: challenge.question_type,
                    answer_type: challenge.answer_type,
                    answers,
                });
            }
        },
    );
}

fn draw_error_banner(ui: &mut egui::Ui, pal: &ZaloPalette, inner_w: f32, msg: &str) {
    Frame::new()
        .fill(pal.danger_banner_bg)
        .corner_radius(CornerRadius::same(8))
        .inner_margin(Margin::symmetric(12, 8))
        .stroke(Stroke::new(1.0, pal.danger_red.gamma_multiply(0.35)))
        .show(ui, |ui| {
            let box_w = (inner_w - 24.0).max(140.0);
            ui.set_width(box_w);
            ui.allocate_ui_with_layout(
                Vec2::new(box_w, 0.0),
                Layout::top_down(Align::LEFT),
                |ui| {
                    ui.add(
                        egui::Label::new(
                            RichText::new(msg)
                                .size(theme::scaled_size(12.5))
                                .color(pal.danger_red),
                        )
                        .wrap(),
                    );
                },
            );
        });
}

fn draw_footer_bar(
    ui: &mut egui::Ui,
    state: &mut AppState,
    runtime: &RuntimeHandle,
    pal: &ZaloPalette,
    card_w: f32,
) {
    let lang = state.settings.ui_language.clone();
    let is_dark = theme::resolve_dark_mode(state.theme);
    let (toggle_label, toggle_icon) = if is_dark {
        (tr(&lang, "Giao diện Sáng"), IconKind::Sun)
    } else {
        (tr(&lang, "Giao diện Tối"), IconKind::Moon)
    };
    let next_mode = match (state.theme, is_dark) {
        (ThemeMode::GlassDark, _) => ThemeMode::GlassLight,
        (ThemeMode::GlassLight, _) => ThemeMode::GlassDark,
        (_, true) => ThemeMode::Light,
        (_, false) => ThemeMode::Dark,
    };

    ui.allocate_ui(Vec2::new(card_w, 30.0), |ui| {
        ui.set_width(card_w);
        ui.horizontal_wrapped(|ui| {
            ui.spacing_mut().item_spacing = Vec2::new(10.0, 6.0);

            ui.horizontal(|ui| {
                ui.spacing_mut().item_spacing.x = 5.0;
                let (ic_r, _) = ui.allocate_exact_size(Vec2::splat(14.0), Sense::hover());
                icons::paint_icon(
                    ui.painter(),
                    ic_r.center(),
                    14.0,
                    toggle_icon,
                    pal.text_secondary,
                );
                let toggle_btn = egui::Button::new(
                    RichText::new(toggle_label)
                        .size(theme::scaled_size(12.5))
                        .color(pal.text_secondary),
                )
                .frame(false);
                let resp = ui.add(toggle_btn).on_hover_cursor(CursorIcon::PointingHand);
                resp.widget_info(|| {
                    egui::WidgetInfo::labeled(egui::Role::Button, true, toggle_label)
                });
                if resp.clicked() {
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
            });

            ui.horizontal(|ui| {
                ui.spacing_mut().item_spacing.x = 4.0;
                let is_en = state.settings.ui_language.eq_ignore_ascii_case("en");
                for (code, label, active) in [
                    ("vi", tr(&lang, "Tiếng Việt"), !is_en),
                    ("en", tr(&lang, "English"), is_en),
                ] {
                    let txt = if active {
                        theme::semibold(label, 12.0, pal.accent_blue)
                    } else {
                        RichText::new(label)
                            .size(theme::scaled_size(12.0))
                            .color(pal.text_secondary)
                    };
                    let resp = ui
                        .add(
                            egui::Button::new(txt)
                                .fill(if active {
                                    pal.selected_bg
                                } else {
                                    Color32::TRANSPARENT
                                })
                                .stroke(if active {
                                    Stroke::new(1.0, pal.border)
                                } else {
                                    Stroke::NONE
                                })
                                .corner_radius(CornerRadius::same(6))
                                .min_size(Vec2::new(0.0, 24.0)),
                        )
                        .on_hover_cursor(CursorIcon::PointingHand);
                    resp.widget_info(|| {
                        egui::WidgetInfo::labeled(egui::Role::Button, true, label)
                    });
                    if resp.clicked() && !active {
                        state.settings.ui_language = code.to_string();
                        runtime.send(UiCommand::UpdateSettings(state.settings.clone()));
                    }
                }
            });

            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                ui.spacing_mut().item_spacing.x = 5.0;
                let proxy_configured = !state.settings.proxy_url.trim().is_empty();
                let proxy_color = if state.login_proxy_open || proxy_configured {
                    pal.accent_blue
                } else {
                    pal.text_secondary
                };
                let proxy_label = tr(&lang, "Cài đặt Proxy");
                let proxy_btn = egui::Button::new(
                    RichText::new(proxy_label)
                        .size(theme::scaled_size(12.5))
                        .color(proxy_color),
                )
                .frame(false);
                let mut resp = ui.add(proxy_btn).on_hover_cursor(CursorIcon::PointingHand);
                if proxy_configured {
                    resp = resp.on_hover_text(state.settings.proxy_url.trim());
                }
                resp.widget_info(|| {
                    egui::WidgetInfo::labeled(egui::Role::Button, true, proxy_label)
                });
                if resp.clicked() {
                    state.login_proxy_open = !state.login_proxy_open;
                    ui.ctx()
                        .data_mut(|d| d.remove::<String>(login_proxy_error_id()));
                    if state.login_proxy_open {
                        state.login_proxy_input = state.settings.proxy_url.clone();
                    }
                }
                let (ic_r, _) = ui.allocate_exact_size(Vec2::splat(14.0), Sense::hover());
                icons::paint_icon(
                    ui.painter(),
                    ic_r.center(),
                    13.5,
                    IconKind::Settings,
                    proxy_color,
                );
            });
        });
    });

    if state.login_proxy_open {
        let proxy_err = ui
            .ctx()
            .data(|d| d.get_temp::<String>(login_proxy_error_id()));
        ui.add_space(6.0);
        Frame::new()
            .fill(pal.card_bg)
            .corner_radius(CornerRadius::same(10))
            .inner_margin(Margin::symmetric(12, 10))
            .stroke(Stroke::new(1.0, pal.border))
            .show(ui, |ui| {
                let bar_w = (card_w - 24.0).max(220.0);
                ui.set_width(bar_w);
                ui.allocate_ui_with_layout(
                    Vec2::new(bar_w, 32.0),
                    Layout::left_to_right(Align::Center),
                    |ui| {
                        ui.spacing_mut().item_spacing.x = 6.0;
                        let apply_w = 64.0;
                        let clear_w = 52.0;
                        let input_w = (bar_w - apply_w - clear_w - 12.0).max(96.0);
                        let resp = ui.add_sized(
                            Vec2::new(input_w, 30.0),
                            TextEdit::singleline(&mut state.login_proxy_input)
                                .id(Id::unique("login_proxy_input"))
                                .hint_text(tr(&lang, "http://127.0.0.1:8080 hoặc để trống"))
                                .margin(Margin::symmetric(8, 6)),
                        );
                        if resp.changed() {
                            ui.ctx()
                                .data_mut(|d| d.remove::<String>(login_proxy_error_id()));
                        }
                        let enter_save =
                            resp.lost_focus() && ui.input(|i| i.key_pressed(Key::Enter));

                        let save_clicked = ui
                            .add(
                                egui::Button::new(theme::semibold(
                                    tr(&lang, "Áp dụng"),
                                    12.5,
                                    Color32::WHITE,
                                ))
                                .fill(pal.primary_btn_bg)
                                .stroke(Stroke::NONE)
                                .corner_radius(CornerRadius::same(7))
                                .min_size(Vec2::new(apply_w, 30.0)),
                            )
                            .on_hover_cursor(CursorIcon::PointingHand)
                            .clicked();
                        if save_clicked || enter_save {
                            let trimmed = state.login_proxy_input.trim().to_string();
                            if !is_valid_proxy_url(&trimmed) {
                                ui.ctx().data_mut(|d| {
                                    d.insert_temp(
                                        login_proxy_error_id(),
                                        tr(
                                            &lang,
                                            "Địa chỉ Proxy không hợp lệ (ví dụ: http://127.0.0.1:8080).",
                                        )
                                        .to_string(),
                                    );
                                });
                            } else {
                                ui.ctx()
                                    .data_mut(|d| d.remove::<String>(login_proxy_error_id()));
                                state.settings.proxy_url = trimmed.clone();
                                state.login_proxy_input = trimmed.clone();
                                state.login_proxy_open = false;
                                runtime.send(UiCommand::UpdateProxy(trimmed));
                            }
                        }

                        if ui
                            .add(
                                egui::Button::new(
                                    RichText::new(tr(&lang, "Xóa"))
                                        .size(theme::scaled_size(12.5))
                                        .color(pal.text_primary),
                                )
                                .fill(pal.input_bg)
                                .stroke(Stroke::new(1.0, pal.border))
                                .corner_radius(CornerRadius::same(7))
                                .min_size(Vec2::new(clear_w, 30.0)),
                            )
                            .on_hover_cursor(CursorIcon::PointingHand)
                            .clicked()
                        {
                            ui.ctx()
                                .data_mut(|d| d.remove::<String>(login_proxy_error_id()));
                            state.login_proxy_input.clear();
                            state.settings.proxy_url.clear();
                            state.login_proxy_open = false;
                            runtime.send(UiCommand::UpdateProxy(String::new()));
                        }
                    },
                );
                if let Some(err) = proxy_err {
                    ui.add_space(6.0);
                    ui.label(
                        RichText::new(err)
                            .size(theme::scaled_size(11.5))
                            .color(pal.danger_red),
                    );
                }
            });
    }
}

fn primary_button(ui: &mut egui::Ui, pal: &ZaloPalette, text: &str) -> egui::Response {
    let resp = ui.add(
        egui::Button::new(theme::semibold(text, 13.5, Color32::WHITE))
            .fill(pal.primary_btn_bg)
            .stroke(Stroke::NONE)
            .corner_radius(CornerRadius::same(8))
            .min_size(Vec2::new(144.0, 36.0)),
    );
    motion::paint_press_feedback(ui, &resp, 8.0, true);
    resp.on_hover_cursor(CursorIcon::PointingHand)
}

fn secondary_button(ui: &mut egui::Ui, pal: &ZaloPalette, text: &str) -> egui::Response {
    let dark_surface = ui.visuals().dark_mode;
    let resp = ui.add(
        egui::Button::new(
            RichText::new(text)
                .size(theme::scaled_size(13.0))
                .color(pal.text_primary),
        )
        .fill(pal.input_bg)
        .stroke(Stroke::new(1.0, pal.border))
        .corner_radius(CornerRadius::same(8))
        .min_size(Vec2::new(144.0, 36.0)),
    );
    motion::paint_press_feedback(ui, &resp, 8.0, dark_surface);
    resp.on_hover_cursor(CursorIcon::PointingHand)
}

fn full_primary_button(
    ui: &mut egui::Ui,
    pal: &ZaloPalette,
    width: f32,
    text: &str,
    enabled: bool,
) -> egui::Response {
    let btn = egui::Button::new(theme::semibold(
        text,
        13.5,
        if enabled {
            Color32::WHITE
        } else {
            pal.text_muted
        },
    ))
    .fill(if enabled {
        pal.primary_btn_bg
    } else {
        pal.input_bg
    })
    .stroke(if enabled {
        Stroke::NONE
    } else {
        Stroke::new(1.0, pal.border)
    })
    .corner_radius(CornerRadius::same(8))
    .min_size(Vec2::new(width, 38.0));
    theme::action_button(ui, enabled, btn)
}

fn full_secondary_button(
    ui: &mut egui::Ui,
    pal: &ZaloPalette,
    width: f32,
    text: &str,
) -> egui::Response {
    let dark_surface = ui.visuals().dark_mode;
    let resp = ui.add(
        egui::Button::new(
            RichText::new(text)
                .size(theme::scaled_size(13.0))
                .color(pal.text_primary),
        )
        .fill(pal.input_bg)
        .stroke(Stroke::new(1.0, pal.border))
        .corner_radius(CornerRadius::same(8))
        .min_size(Vec2::new(width, 36.0)),
    );
    motion::paint_press_feedback(ui, &resp, 8.0, dark_surface);
    resp.on_hover_cursor(CursorIcon::PointingHand)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_country(iso: &str, code: &str, name: &str) -> SupportCountry {
        SupportCountry {
            country_code: code.to_string(),
            iso_country_code: iso.to_string(),
            country_name: name.to_string(),
        }
    }

    #[test]
    fn countdown_formatting_formats_mm_ss_and_clamps_negative() {
        assert_eq!(format_countdown_mm_ss(0), "00:00");
        assert_eq!(format_countdown_mm_ss(5), "00:05");
        assert_eq!(format_countdown_mm_ss(60), "01:00");
        assert_eq!(format_countdown_mm_ss(100), "01:40");
        assert_eq!(format_countdown_mm_ss(180), "03:00");
        assert_eq!(format_countdown_mm_ss(-12), "00:00");
    }

    #[test]
    fn remaining_timers_handle_boundaries_and_div_ceil() {
        assert_eq!(qr_remaining_secs(1_000, 100, 1_000), 100);
        assert_eq!(qr_remaining_secs(1_000, 180, 61_000), 120);
        assert_eq!(qr_remaining_secs(1_000, 0, 1_000), 100);
        assert_eq!(qr_remaining_secs(1_000, 100, 150_000), 0);

        assert_eq!(rate_limit_remaining_secs(10_000, 10_000), 0);
        assert_eq!(rate_limit_remaining_secs(10_001, 10_000), 1);
        assert_eq!(rate_limit_remaining_secs(11_000, 10_000), 1);
        assert_eq!(rate_limit_remaining_secs(11_001, 10_000), 2);
        assert_eq!(rate_limit_remaining_secs(9_000, 10_000), 0);

        assert_eq!(security_question_remaining_secs(10_000, 10_000), 30);
        assert_eq!(security_question_remaining_secs(10_000, 39_500), 1);
        assert_eq!(security_question_remaining_secs(10_000, 40_000), 0);
        assert_eq!(security_question_remaining_secs(10_000, 50_000), 0);

        assert_eq!(captcha_remaining_secs(0, 10_000), 0);
        assert_eq!(captcha_remaining_secs(10_500, 10_000), 1);
        assert_eq!(captcha_remaining_secs(10_000, 10_000), 0);
    }

    #[test]
    fn country_filtering_matches_name_iso_code_and_deduplicates() {
        let vn = sample_country("VN", "84", "Vietnam");
        let tw = sample_country("TW", "886", "Taiwan");
        let jp = sample_country("JP", "81", "Japan");
        let us = sample_country("US", "1", "United States");

        let often = vec![vn.clone(), tw.clone()];
        let all = vec![jp.clone(), us.clone(), vn.clone()];

        let (often_empty_q, all_empty_q) = filter_countries(&often, &all, "   ");
        assert_eq!(often_empty_q.len(), 2);
        assert_eq!(all_empty_q.len(), 3);

        let (often_vn, all_vn) = filter_countries(&often, &all, "viet");
        assert!(often_vn.is_empty());
        assert_eq!(all_vn, vec![&vn]);

        let (_, by_plus_code) = filter_countries(&often, &all, "+84");
        assert_eq!(by_plus_code, vec![&vn]);

        let (_, by_iso) = filter_countries(&often, &all, "tw");
        assert_eq!(by_iso, vec![&tw]);

        let (_, by_bare_plus) = filter_countries(&often, &all, "+");
        assert!(by_bare_plus.is_empty());

        let (_, by_missing) = filter_countries(&often, &all, "zzz");
        assert!(by_missing.is_empty());
    }

    #[test]
    fn credential_input_validation_requires_all_fields_and_token() {
        assert!(validate_password_login_inputs("vi", "", "pass", "ABCD", "tok").is_err());
        assert!(validate_password_login_inputs("vi", "   ", "pass", "ABCD", "tok").is_err());
        assert!(validate_password_login_inputs("vi", "0912345678", "", "ABCD", "tok").is_err());
        assert!(validate_password_login_inputs("vi", "0912345678", "pass", "ABCD", "").is_err());
        assert!(validate_password_login_inputs("vi", "0912345678", "pass", "   ", "tok").is_err());
        assert!(
            validate_password_login_inputs("vi", "0912345678", "pass word", "ABCD", "tok").is_ok()
        );
        assert!(
            validate_enterprise_login_inputs("vi", "invalid", "pass", "ABCD", "tok").is_err()
        );
        assert!(
            validate_enterprise_login_inputs("vi", "user@corp.vn", "pass", "ABCD", "tok").is_ok()
        );
    }

    #[test]
    fn security_question_toggling_supports_single_and_multi_select() {
        let mut multi = Vec::new();
        toggle_security_answer(&mut multi, 1, "u1");
        toggle_security_answer(&mut multi, 1, "u2");
        assert_eq!(multi, vec!["u1", "u2"]);
        toggle_security_answer(&mut multi, 1, "u1");
        assert_eq!(multi, vec!["u2"]);

        let mut single = Vec::new();
        toggle_security_answer(&mut single, 0, "u1");
        assert_eq!(single, vec!["u1"]);
        toggle_security_answer(&mut single, 0, "u2");
        assert_eq!(single, vec!["u2"]);
        toggle_security_answer(&mut single, 2, "u3");
        assert_eq!(single, vec!["u3"]);
    }

    #[test]
    fn proxy_url_validation_accepts_empty_and_supported_schemes_only() {
        assert!(is_valid_proxy_url(""));
        assert!(is_valid_proxy_url("   "));
        assert!(is_valid_proxy_url("http://127.0.0.1:8080"));
        assert!(is_valid_proxy_url("https://user:pass@proxy.example.com:8443"));
        assert!(is_valid_proxy_url("socks5://127.0.0.1:1080"));
        assert!(is_valid_proxy_url("socks5h://localhost:1080"));
        assert!(!is_valid_proxy_url("127.0.0.1:8080"));
        assert!(!is_valid_proxy_url("ftp://127.0.0.1:21"));
        assert!(!is_valid_proxy_url("http://"));
        assert!(!is_valid_proxy_url("http://127.0.0.1:8080 bad"));
    }
}
