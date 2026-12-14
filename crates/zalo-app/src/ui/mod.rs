pub mod avatar;
pub mod call_view;
pub mod chat_view;
pub mod contacts_view;
pub mod conversation_list;
pub mod emoticons;
pub mod icons;
pub mod login_view;
pub mod modals;
pub mod motion;
pub mod nav_rail;
pub mod right_drawer;
pub mod zalo_emoji_data;

pub(crate) fn request_local_texture_if_needed(
    state: &mut crate::state::AppState,
    runtime: &crate::runtime::RuntimeHandle,
    key: &str,
    path: &std::path::Path,
    now_ms: i64,
    skip_request: bool,
) {
    if skip_request || path.as_os_str().is_empty() {
        return;
    }
    if state.claim_image_request(key, now_ms) {
        runtime.send(crate::state::UiCommand::LoadLocalImage {
            key: key.to_string(),
            path: path.to_path_buf(),
        });
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum OpenUrlAction {
    GroupInviteInApp(String),
    ExternalBrowser(String),
    Ignore,
}

pub(crate) fn normalize_open_url(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    if let Some(group_link) = crate::platform::normalize_group_invite_link(trimmed) {
        return Some(group_link);
    }
    if trimmed
        .get(..8)
        .is_some_and(|prefix| prefix.eq_ignore_ascii_case("https://"))
    {
        let rest = trimmed[8..].trim_start();
        return (!rest.is_empty()).then(|| format!("https://{rest}"));
    }
    if trimmed
        .get(..7)
        .is_some_and(|prefix| prefix.eq_ignore_ascii_case("http://"))
    {
        let rest = trimmed[7..].trim_start();
        return (!rest.is_empty()).then(|| format!("http://{rest}"));
    }
    let lower = trimmed.to_ascii_lowercase();
    if !lower.contains("://")
        && !["javascript:", "data:", "vbscript:", "file:"]
            .iter()
            .any(|scheme| lower.starts_with(scheme))
    {
        Some(format!("https://{trimmed}"))
    } else {
        None
    }
}

pub(crate) fn classify_open_url(raw_url: &str) -> OpenUrlAction {
    let trimmed = raw_url.trim();
    if trimmed.is_empty() {
        return OpenUrlAction::Ignore;
    }
    if let Some(group_link) = crate::platform::normalize_group_invite_link(trimmed) {
        return OpenUrlAction::GroupInviteInApp(group_link);
    }
    if let Some(url) = normalize_open_url(trimmed) {
        return OpenUrlAction::ExternalBrowser(url);
    }
    OpenUrlAction::Ignore
}

pub(crate) fn open_group_invite_link_in_app(
    state: &mut crate::state::AppState,
    runtime: &crate::runtime::RuntimeHandle,
    normalized_link: String,
) {
    state.modal = crate::state::ModalKind::JoinGroupByLink {
        link_input: normalized_link.clone(),
        loading: true,
        preview: None,
        error: None,
    };
    runtime.send(crate::state::UiCommand::LookupGroupByLink(normalized_link));
}

pub(crate) fn open_url_in_app_or_browser(
    ctx: &egui::Context,
    state: &mut crate::state::AppState,
    runtime: &crate::runtime::RuntimeHandle,
    raw_url: &str,
) -> bool {
    match classify_open_url(raw_url) {
        OpenUrlAction::GroupInviteInApp(group_link) => {
            open_group_invite_link_in_app(state, runtime, group_link);
            if ctx.viewport_id() != egui::ViewportId::ROOT {
                ctx.send_viewport_cmd_to(
                    egui::ViewportId::ROOT,
                    egui::ViewportCommand::Minimized(false),
                );
                ctx.send_viewport_cmd_to(
                    egui::ViewportId::ROOT,
                    egui::ViewportCommand::Focus,
                );
                ctx.request_repaint_of(egui::ViewportId::ROOT);
            }
            ctx.request_repaint();
            true
        }
        OpenUrlAction::ExternalBrowser(url) => {
            ctx.open_url(egui::OpenUrl::new_tab(url));
            false
        }
        OpenUrlAction::Ignore => false,
    }
}

#[cfg(test)]
mod tests {
    use super::{OpenUrlAction, classify_open_url, normalize_open_url};

    #[test]
    fn normalizes_and_classifies_group_invite_links_and_external_urls() {
        assert_eq!(
            classify_open_url("https://zalo.me/g/4asacxeyat6fp498x9uw"),
            OpenUrlAction::GroupInviteInApp(
                "https://zalo.me/g/4asacxeyat6fp498x9uw".to_string()
            )
        );
        assert_eq!(
            classify_open_url("http://www.zalo.me/g/abc123/?from=chat"),
            OpenUrlAction::GroupInviteInApp("https://zalo.me/g/abc123".to_string())
        );
        assert_eq!(
            classify_open_url("https://chat.zalo.me/g/abc123"),
            OpenUrlAction::GroupInviteInApp("https://zalo.me/g/abc123".to_string())
        );
        assert_eq!(
            classify_open_url("https://zaloapp.com/g/abc123"),
            OpenUrlAction::GroupInviteInApp("https://zaloapp.com/g/abc123".to_string())
        );
        assert_eq!(
            classify_open_url("zalo://g/abc123"),
            OpenUrlAction::GroupInviteInApp("https://zalo.me/g/abc123".to_string())
        );
        assert_eq!(
            classify_open_url("zalo.me/g/abc123"),
            OpenUrlAction::GroupInviteInApp("https://zalo.me/g/abc123".to_string())
        );

        assert_eq!(
            classify_open_url("https://zalo.me/0901234567"),
            OpenUrlAction::ExternalBrowser("https://zalo.me/0901234567".to_string())
        );
        assert_eq!(
            classify_open_url("https://example.com/a"),
            OpenUrlAction::ExternalBrowser("https://example.com/a".to_string())
        );
        assert_eq!(
            normalize_open_url("HTTP://Example.com/Path"),
            Some("http://Example.com/Path".to_string())
        );
        assert_eq!(normalize_open_url("https://"), None);
        assert_eq!(normalize_open_url("http://"), None);

        assert_eq!(classify_open_url("javascript:alert(1)"), OpenUrlAction::Ignore);
        assert_eq!(classify_open_url("data:text/html,hi"), OpenUrlAction::Ignore);
        assert_eq!(classify_open_url("vbscript:msgbox(1)"), OpenUrlAction::Ignore);
        assert_eq!(classify_open_url("file:///c:/test"), OpenUrlAction::Ignore);
        assert_eq!(classify_open_url("   "), OpenUrlAction::Ignore);
    }
}
