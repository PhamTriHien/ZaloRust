pub mod avatar;
pub mod chat_view;
pub mod contacts_view;
pub mod conversation_list;
pub mod emoticons;
pub mod icons;
pub mod login_view;
pub mod modals;
pub mod nav_rail;
pub mod right_drawer;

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
