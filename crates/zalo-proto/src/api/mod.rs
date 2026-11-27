pub mod catalog;
pub mod conversations;
pub mod e2ee;
pub mod friends;
pub mod groups;
pub mod messaging;
pub mod stickers;
pub mod transfer;
pub mod voip;
pub mod zcloud;

/// Infers image MIME type from a filename extension for avatar multipart uploads.
pub(crate) fn image_mime_for_filename(filename: &str) -> &'static str {
    let lower = filename.trim().to_ascii_lowercase();
    if lower.ends_with(".png") {
        "image/png"
    } else if lower.ends_with(".webp") {
        "image/webp"
    } else {
        "image/jpeg"
    }
}
