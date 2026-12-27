use std::collections::HashSet;

use image::GrayImage;
use rxing::common::{GlobalHistogramBinarizer, HybridBinarizer};
use rxing::qrcode::QRCodeReader;
use rxing::{BarcodeFormat, BinaryBitmap, DecodeHints, Luma8Source, Reader};

const MIN_QR_DIM: u32 = 16;
const MAX_FULL_PASS_DIM: u32 = 1600;

#[derive(Debug, Clone, PartialEq)]
pub struct QrDecodedImage {
    pub text: String,
    pub center_norm: Option<(f32, f32)>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum QrDecodeError {
    InvalidImage,
    NotFound,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VietQrInfo {
    pub bank_bin: String,
    pub account_number: String,
    pub service_code: Option<String>,
    pub amount: Option<String>,
    pub memo: Option<String>,
    pub raw: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WifiQrInfo {
    pub ssid: String,
    pub password: String,
    pub security: String,
    pub hidden: bool,
    pub raw: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum QrPayloadKind {
    ZaloGroupInvite {
        normalized_link: String,
        raw: String,
    },
    ZaloQrShortLink {
        url: String,
    },
    ZaloPcLoginQr {
        raw: String,
    },
    ZaloUserTarget {
        id: Option<String>,
        phone: Option<String>,
        username: Option<String>,
        raw: String,
    },
    VietQr(VietQrInfo),
    Wifi(WifiQrInfo),
    PhoneNumber {
        phone: String,
        raw: String,
    },
    WebUrl {
        url: String,
    },
    PlainText {
        text: String,
    },
}

fn qr_decode_hints() -> DecodeHints {
    let mut formats = HashSet::with_capacity(1);
    formats.insert(BarcodeFormat::QR_CODE);
    DecodeHints {
        PossibleFormats: Some(formats),
        TryHarder: Some(true),
        AlsoInverted: Some(true),
        ..Default::default()
    }
}

fn rxing_center_norm(
    points: &[rxing::Point],
    width: u32,
    height: u32,
    pad: u32,
) -> Option<(f32, f32)> {
    if points.is_empty() || width == 0 || height == 0 {
        return None;
    }
    let (cx, cy) = if points.len() >= 3 {
        ((points[0].x + points[2].x) * 0.5, (points[0].y + points[2].y) * 0.5)
    } else {
        let inv = 1.0 / (points.len() as f32);
        let sx: f32 = points.iter().map(|p| p.x).sum();
        let sy: f32 = points.iter().map(|p| p.y).sum();
        (sx * inv, sy * inv)
    };
    let nx = ((cx - pad as f32) / width as f32).clamp(0.0, 1.0);
    let ny = ((cy - pad as f32) / height as f32).clamp(0.0, 1.0);
    Some((nx, ny))
}

fn try_decode_rxing(
    luma: &[u8],
    width: u32,
    height: u32,
    orig_w: u32,
    orig_h: u32,
    pad: u32,
    hints: &DecodeHints,
) -> Option<QrDecodedImage> {
    let mut reader = QRCodeReader::new();
    if let Ok(source) = Luma8Source::new_with_slice(luma, width, height) {
        let mut bitmap = BinaryBitmap::new(HybridBinarizer::new(source));
        if let Ok(res) = reader.decode_with_hints(&mut bitmap, hints) {
            let text = clean_qr_text(res.getText());
            if !text.is_empty() {
                let center_norm = rxing_center_norm(res.getPoints(), orig_w, orig_h, pad);
                return Some(QrDecodedImage { text, center_norm });
            }
        }
    }
    reader.reset();
    if let Ok(source) = Luma8Source::new_with_slice(luma, width, height) {
        let mut bitmap = BinaryBitmap::new(GlobalHistogramBinarizer::new(source));
        if let Ok(res) = reader.decode_with_hints(&mut bitmap, hints) {
            let text = clean_qr_text(res.getText());
            if !text.is_empty() {
                let center_norm = rxing_center_norm(res.getPoints(), orig_w, orig_h, pad);
                return Some(QrDecodedImage { text, center_norm });
            }
        }
    }
    None
}

fn try_decode_rqrr_slice(
    luma: &[u8],
    width: u32,
    height: u32,
    orig_w: u32,
    orig_h: u32,
    pad: u32,
) -> Option<QrDecodedImage> {
    let gray = GrayImage::from_raw(width, height, luma.to_vec())?;
    let mut prepared = rqrr::PreparedImage::prepare(gray);
    for grid in prepared.detect_grids() {
        if let Ok((_meta, content)) = grid.decode() {
            let text = clean_qr_text(&content);
            if !text.is_empty() {
                let cx = (grid.bounds[0].x + grid.bounds[1].x + grid.bounds[2].x + grid.bounds[3].x)
                    as f32
                    * 0.25;
                let cy = (grid.bounds[0].y + grid.bounds[1].y + grid.bounds[2].y + grid.bounds[3].y)
                    as f32
                    * 0.25;
                let center_norm = if orig_w > 0 && orig_h > 0 {
                    Some((
                        ((cx - pad as f32) / orig_w as f32).clamp(0.0, 1.0),
                        ((cy - pad as f32) / orig_h as f32).clamp(0.0, 1.0),
                    ))
                } else {
                    None
                };
                return Some(QrDecodedImage { text, center_norm });
            }
        }
    }
    None
}

fn pad_luma_white(luma: &[u8], width: u32, height: u32, pad: u32) -> (Vec<u8>, u32, u32) {
    let new_w = width + pad * 2;
    let new_h = height + pad * 2;
    let mut out = vec![255u8; (new_w as usize) * (new_h as usize)];
    let w_usize = width as usize;
    let new_w_usize = new_w as usize;
    let pad_usize = pad as usize;
    for y in 0..(height as usize) {
        let src_start = y * w_usize;
        let dst_start = (y + pad_usize) * new_w_usize + pad_usize;
        out[dst_start..dst_start + w_usize].copy_from_slice(&luma[src_start..src_start + w_usize]);
    }
    (out, new_w, new_h)
}

fn invert_luma(luma: &[u8]) -> Vec<u8> {
    luma.iter().map(|&v| 255u8.saturating_sub(v)).collect()
}

fn downscale_luma_bilinear(
    luma: &[u8],
    width: u32,
    height: u32,
    new_w: u32,
    new_h: u32,
) -> Vec<u8> {
    let mut out = vec![255u8; (new_w as usize) * (new_h as usize)];
    let w = width as usize;
    let h = height as usize;
    let nw = new_w as usize;
    let nh = new_h as usize;
    if w == 0 || h == 0 || nw == 0 || nh == 0 {
        return out;
    }
    let scale_x = w as f32 / nw as f32;
    let scale_y = h as f32 / nh as f32;
    for ny in 0..nh {
        let fy = ((ny as f32 + 0.5) * scale_y - 0.5).clamp(0.0, (h - 1) as f32);
        let y0 = fy.floor() as usize;
        let y1 = (y0 + 1).min(h - 1);
        let wy = fy - y0 as f32;
        let row0 = y0 * w;
        let row1 = y1 * w;
        for nx in 0..nw {
            let fx = ((nx as f32 + 0.5) * scale_x - 0.5).clamp(0.0, (w - 1) as f32);
            let x0 = fx.floor() as usize;
            let x1 = (x0 + 1).min(w - 1);
            let wx = fx - x0 as f32;
            let v00 = f32::from(luma[row0 + x0]);
            let v10 = f32::from(luma[row0 + x1]);
            let v01 = f32::from(luma[row1 + x0]);
            let v11 = f32::from(luma[row1 + x1]);
            let top = v00 + (v10 - v00) * wx;
            let bot = v01 + (v11 - v01) * wx;
            out[ny * nw + nx] = (top + (bot - top) * wy).round().clamp(0.0, 255.0) as u8;
        }
    }
    out
}

/// 3x3 dark dilation (min-filter) reconnects circular/rounded QR dot modules
/// into solid finder and alignment squares so QR detectors lock onto stylized codes.
fn min_filter_3x3(luma: &[u8], width: u32, height: u32) -> Vec<u8> {
    let w = width as usize;
    let h = height as usize;
    if w < 3 || h < 3 {
        return luma.to_vec();
    }
    let mut horiz = vec![255u8; w * h];
    for y in 0..h {
        let row = y * w;
        horiz[row] = luma[row].min(luma[row + 1]);
        for x in 1..(w - 1) {
            horiz[row + x] = luma[row + x - 1].min(luma[row + x]).min(luma[row + x + 1]);
        }
        horiz[row + w - 1] = luma[row + w - 2].min(luma[row + w - 1]);
    }
    let mut out = vec![255u8; w * h];
    for x in 0..w {
        out[x] = horiz[x].min(horiz[w + x]);
    }
    for y in 1..(h - 1) {
        let r_prev = (y - 1) * w;
        let r_curr = y * w;
        let r_next = (y + 1) * w;
        for x in 0..w {
            out[r_curr + x] = horiz[r_prev + x]
                .min(horiz[r_curr + x])
                .min(horiz[r_next + x]);
        }
    }
    let last = (h - 1) * w;
    let prev = (h - 2) * w;
    for x in 0..w {
        out[last + x] = horiz[prev + x].min(horiz[last + x]);
    }
    out
}

fn box_blur_3x3(luma: &[u8], width: u32, height: u32) -> Vec<u8> {
    let w = width as usize;
    let h = height as usize;
    if w < 3 || h < 3 {
        return luma.to_vec();
    }
    let mut horiz = vec![0u16; w * h];
    for y in 0..h {
        let row = y * w;
        horiz[row] = u16::from(luma[row]) * 2 + u16::from(luma[row + 1]);
        for x in 1..(w - 1) {
            horiz[row + x] =
                u16::from(luma[row + x - 1]) + u16::from(luma[row + x]) + u16::from(luma[row + x + 1]);
        }
        horiz[row + w - 1] = u16::from(luma[row + w - 2]) + u16::from(luma[row + w - 1]) * 2;
    }
    let mut out = vec![0u8; w * h];
    for x in 0..w {
        out[x] = ((horiz[x] * 2 + horiz[w + x] + 4) / 9) as u8;
    }
    for y in 1..(h - 1) {
        let r_prev = (y - 1) * w;
        let r_curr = y * w;
        let r_next = (y + 1) * w;
        for x in 0..w {
            out[r_curr + x] = ((horiz[r_prev + x] + horiz[r_curr + x] + horiz[r_next + x] + 4) / 9) as u8;
        }
    }
    let last = (h - 1) * w;
    let prev = (h - 2) * w;
    for x in 0..w {
        out[last + x] = ((horiz[prev + x] + horiz[last + x] * 2 + 4) / 9) as u8;
    }
    out
}

fn flip_luma_horizontal(luma: &[u8], width: u32, height: u32) -> Vec<u8> {
    let w = width as usize;
    let h = height as usize;
    let mut out = vec![0u8; w * h];
    for y in 0..h {
        let row = y * w;
        for x in 0..w {
            out[row + (w - 1 - x)] = luma[row + x];
        }
    }
    out
}

fn crop_luma_region(
    luma: &[u8],
    width: u32,
    x0: u32,
    y0: u32,
    crop_w: u32,
    crop_h: u32,
) -> Vec<u8> {
    let w = width as usize;
    let cw = crop_w as usize;
    let ch = crop_h as usize;
    let sx = x0 as usize;
    let sy = y0 as usize;
    let mut out = Vec::with_capacity(cw * ch);
    for dy in 0..ch {
        let start = (sy + dy) * w + sx;
        out.extend_from_slice(&luma[start..start + cw]);
    }
    out
}

fn try_decode_luma_both_engines(
    luma: &[u8],
    width: u32,
    height: u32,
    hints: &DecodeHints,
) -> Option<QrDecodedImage> {
    if width < MIN_QR_DIM || height < MIN_QR_DIM {
        return None;
    }
    if let Some(found) = try_decode_rxing(luma, width, height, width, height, 0, hints) {
        return Some(found);
    }
    if let Some(found) = try_decode_rqrr_slice(luma, width, height, width, height, 0) {
        return Some(found);
    }
    let inv = invert_luma(luma);
    if let Some(found) = try_decode_rqrr_slice(&inv, width, height, width, height, 0) {
        return Some(found);
    }
    let pad = (width.min(height) / 25).clamp(12, 40);
    let (padded, pw, ph) = pad_luma_white(luma, width, height, pad);
    if let Some(found) = try_decode_rxing(&padded, pw, ph, width, height, pad, hints) {
        return Some(found);
    }
    if let Some(found) = try_decode_rqrr_slice(&padded, pw, ph, width, height, pad) {
        return Some(found);
    }
    None
}

fn try_decode_luma_enhanced(
    luma: &[u8],
    width: u32,
    height: u32,
    hints: &DecodeHints,
) -> Option<QrDecodedImage> {
    if let Some(found) = try_decode_luma_both_engines(luma, width, height, hints) {
        return Some(found);
    }

    // Half-resolution pass (helps stylized dot QR codes and large high-DPI captures).
    if width >= 160 && height >= 160 {
        let hw = (width / 2).max(MIN_QR_DIM);
        let hh = (height / 2).max(MIN_QR_DIM);
        let half = downscale_luma_bilinear(luma, width, height, hw, hh);
        if let Some(found) = try_decode_luma_both_engines(&half, hw, hh, hints) {
            return Some(found);
        }
        let half_dilated = min_filter_3x3(&half, hw, hh);
        if let Some(found) = try_decode_luma_both_engines(&half_dilated, hw, hh, hints) {
            return Some(found);
        }
        let half_blurred = box_blur_3x3(&half, hw, hh);
        if let Some(found) = try_decode_luma_both_engines(&half_blurred, hw, hh, hints) {
            return Some(found);
        }
    }

    // Morphological dark-dilation and blur at native resolution for circular-dot QR codes.
    if width <= MAX_FULL_PASS_DIM && height <= MAX_FULL_PASS_DIM {
        let dilated = min_filter_3x3(luma, width, height);
        if let Some(found) = try_decode_luma_both_engines(&dilated, width, height, hints) {
            return Some(found);
        }
        let dilated2 = min_filter_3x3(&dilated, width, height);
        if let Some(found) = try_decode_luma_both_engines(&dilated2, width, height, hints) {
            return Some(found);
        }
        let blurred = box_blur_3x3(luma, width, height);
        if let Some(found) = try_decode_luma_both_engines(&blurred, width, height, hints) {
            return Some(found);
        }
    }

    // Quarter-resolution pass for very high-res photos/screenshots.
    if width >= 900 && height >= 900 {
        let qw = (width / 4).max(MIN_QR_DIM);
        let qh = (height / 4).max(MIN_QR_DIM);
        let quarter = downscale_luma_bilinear(luma, width, height, qw, qh);
        if let Some(found) = try_decode_luma_both_engines(&quarter, qw, qh, hints) {
            return Some(found);
        }
        let q_dilated = min_filter_3x3(&quarter, qw, qh);
        if let Some(found) = try_decode_luma_both_engines(&q_dilated, qw, qh, hints) {
            return Some(found);
        }
    }

    None
}

fn try_decode_tiled_crops(
    luma: &[u8],
    width: u32,
    height: u32,
    hints: &DecodeHints,
) -> Option<QrDecodedImage> {
    if width < 520 && height < 520 {
        return None;
    }
    let regions: [(f32, f32, f32, f32); 5] = [
        (0.175, 0.175, 0.65, 0.65), // Center crop (catches centered QR cards in screenshots)
        (0.0, 0.0, 0.60, 0.60),     // Top-left
        (0.40, 0.0, 0.60, 0.60),    // Top-right
        (0.0, 0.40, 0.60, 0.60),    // Bottom-left
        (0.40, 0.40, 0.60, 0.60),   // Bottom-right
    ];
    for (fx, fy, fw, fh) in regions {
        let x0 = ((width as f32) * fx).floor() as u32;
        let y0 = ((height as f32) * fy).floor() as u32;
        let cw = (((width as f32) * fw).round() as u32).min(width.saturating_sub(x0));
        let ch = (((height as f32) * fh).round() as u32).min(height.saturating_sub(y0));
        if cw < MIN_QR_DIM || ch < MIN_QR_DIM {
            continue;
        }
        let tile = crop_luma_region(luma, width, x0, y0, cw, ch);
        if let Some(mut found) = try_decode_luma_enhanced(&tile, cw, ch, hints) {
            found.center_norm = found.center_norm.map(|(nx, ny)| {
                let gx = (x0 as f32 + nx * cw as f32) / width as f32;
                let gy = (y0 as f32 + ny * ch as f32) / height as f32;
                (gx.clamp(0.0, 1.0), gy.clamp(0.0, 1.0))
            });
            return Some(found);
        }
    }
    None
}

/// Decodes a QR code from RGBA8 pixels with full stylized/multi-scale/tiled recovery.
pub fn decode_qr_from_rgba_detailed(
    width: u32,
    height: u32,
    rgba: &[u8],
    allow_mirror: bool,
) -> Option<QrDecodedImage> {
    if width < MIN_QR_DIM || height < MIN_QR_DIM {
        return None;
    }
    let pixel_count = (width as usize).checked_mul(height as usize)?;
    let expected = pixel_count.checked_mul(4)?;
    if rgba.len() < expected {
        return None;
    }

    let mut luma = Vec::with_capacity(pixel_count);
    let mut red_channel = Vec::with_capacity(pixel_count);
    let mut chromatic_pixels = 0usize;
    for px in rgba[..expected].as_chunks::<4>().0 {
        let a = u32::from(px[3]);
        let r = (u32::from(px[0]) * a + 255 * (255 - a)) / 255;
        let g = (u32::from(px[1]) * a + 255 * (255 - a)) / 255;
        let b = (u32::from(px[2]) * a + 255 * (255 - a)) / 255;
        let y = ((r * 299 + g * 587 + b * 114) / 1000).min(255) as u8;
        luma.push(y);
        red_channel.push(r.min(255) as u8);
        if b.abs_diff(r) > 40 || g.abs_diff(r) > 40 {
            chromatic_pixels += 1;
        }
    }

    let hints = qr_decode_hints();

    // Downscale massive full-desktop captures first for fast initial pass.
    if width > MAX_FULL_PASS_DIM || height > MAX_FULL_PASS_DIM {
        let scale = (MAX_FULL_PASS_DIM as f32 / width.max(height) as f32).min(1.0);
        let sw = ((width as f32 * scale).round() as u32).max(MIN_QR_DIM);
        let sh = ((height as f32 * scale).round() as u32).max(MIN_QR_DIM);
        let scaled = downscale_luma_bilinear(&luma, width, height, sw, sh);
        if let Some(found) = try_decode_luma_enhanced(&scaled, sw, sh, &hints) {
            return Some(found);
        }
    } else if let Some(found) = try_decode_luma_enhanced(&luma, width, height, &hints) {
        return Some(found);
    }

    // Colored QR fallback (e.g. Zalo blue #0068FF modules have R=0 on white background).
    if chromatic_pixels * 40 >= pixel_count {
        if width > MAX_FULL_PASS_DIM || height > MAX_FULL_PASS_DIM {
            let scale = (MAX_FULL_PASS_DIM as f32 / width.max(height) as f32).min(1.0);
            let sw = ((width as f32 * scale).round() as u32).max(MIN_QR_DIM);
            let sh = ((height as f32 * scale).round() as u32).max(MIN_QR_DIM);
            let scaled_r = downscale_luma_bilinear(&red_channel, width, height, sw, sh);
            if let Some(found) = try_decode_luma_enhanced(&scaled_r, sw, sh, &hints) {
                return Some(found);
            }
        } else if let Some(found) = try_decode_luma_enhanced(&red_channel, width, height, &hints) {
            return Some(found);
        }
    }

    // Overlapping center & quadrant crops at native resolution for small QRs in screenshots.
    if let Some(found) = try_decode_tiled_crops(&luma, width, height, &hints) {
        return Some(found);
    }

    // Optional horizontal mirror fallback for webcam feeds.
    if allow_mirror {
        let flipped = flip_luma_horizontal(&luma, width, height);
        if let Some(mut found) = try_decode_luma_both_engines(&flipped, width, height, &hints) {
            found.center_norm = found.center_norm.map(|(nx, ny)| (1.0 - nx, ny));
            return Some(found);
        }
    }

    None
}

pub fn decode_qr_from_rgba(width: u32, height: u32, rgba: &[u8]) -> Option<String> {
    decode_qr_from_rgba_detailed(width, height, rgba, false).map(|r| r.text)
}

pub fn decode_qr_from_rgba_mirrorable(width: u32, height: u32, rgba: &[u8]) -> Option<String> {
    decode_qr_from_rgba_detailed(width, height, rgba, true).map(|r| r.text)
}

pub fn decode_qr_from_image_bytes_checked(bytes: &[u8]) -> Result<QrDecodedImage, QrDecodeError> {
    if bytes.is_empty() {
        return Err(QrDecodeError::InvalidImage);
    }
    let img = image::load_from_memory(bytes).map_err(|_| QrDecodeError::InvalidImage)?;
    let rgba = img.to_rgba8();
    decode_qr_from_rgba_detailed(rgba.width(), rgba.height(), rgba.as_raw(), false)
        .ok_or(QrDecodeError::NotFound)
}

pub fn decode_qr_from_image_bytes(bytes: &[u8]) -> Option<String> {
    decode_qr_from_image_bytes_checked(bytes)
        .ok()
        .map(|r| r.text)
}

fn clean_qr_text(raw: &str) -> String {
    raw.trim_start_matches('\u{feff}').trim().to_string()
}

fn strip_prefix_ci<'a>(s: &'a str, prefix: &str) -> Option<&'a str> {
    s.get(..prefix.len())
        .filter(|head| head.eq_ignore_ascii_case(prefix))
        .map(|_| &s[prefix.len()..])
}

fn is_zalo_pc_login_qr(trimmed: &str) -> bool {
    let lower = trimmed.to_ascii_lowercase();
    if lower.starts_with("https://zaloapp.com/qr/l")
        || lower.starts_with("http://zaloapp.com/qr/l")
        || lower.starts_with("zalo://zaloapp.com/qr/l")
    {
        return true;
    }
    if let Some(rest) = trimmed.strip_prefix('Z')
        && let Some((digits, token)) = rest.split_once('@')
        && !digits.is_empty()
        && digits.bytes().all(|b| b.is_ascii_digit())
        && token.len() >= 12
        && token.bytes().all(|b| b.is_ascii_graphic())
    {
        return true;
    }
    false
}

fn parse_zalo_qr_short_link(trimmed: &str) -> Option<String> {
    let rest = strip_prefix_ci(trimmed, "https://")
        .or_else(|| strip_prefix_ci(trimmed, "http://"))
        .or_else(|| strip_prefix_ci(trimmed, "zalo://"))?;
    let host_end = rest.find(['/', '?', '#']).unwrap_or(rest.len());
    let host = &rest[..host_end];
    let path = &rest[host_end..];
    let path_lower = path.to_ascii_lowercase();
    if (host.eq_ignore_ascii_case("zaloapp.com") || host.eq_ignore_ascii_case("www.zaloapp.com"))
        && path_lower.starts_with("/qr/")
        && !path_lower.starts_with("/qr/l")
        && !path_lower.starts_with("/qr/g/")
    {
        return Some(format!("https://zaloapp.com{path}"));
    }
    if host.eq_ignore_ascii_case("qr.zalo.me")
        && path.len() > 1
        && !path_lower.starts_with("/g/")
    {
        return Some(format!("https://qr.zalo.me{path}"));
    }
    None
}

fn crc16_ccitt_false(data: &[u8]) -> u16 {
    let mut crc: u16 = 0xFFFF;
    for &byte in data {
        crc ^= u16::from(byte) << 8;
        for _ in 0..8 {
            if (crc & 0x8000) != 0 {
                crc = (crc << 1) ^ 0x1021;
            } else {
                crc <<= 1;
            }
        }
    }
    crc
}

fn parse_emv_tlv(input: &str) -> Option<Vec<(&str, &str)>> {
    let bytes = input.as_bytes();
    let mut i = 0usize;
    let mut out = Vec::new();
    while i < bytes.len() {
        if i + 4 > bytes.len() {
            return None;
        }
        let tag = input.get(i..i + 2)?;
        let len_str = input.get(i + 2..i + 4)?;
        if !tag.bytes().all(|b| b.is_ascii_digit()) || !len_str.bytes().all(|b| b.is_ascii_digit())
        {
            return None;
        }
        let len: usize = len_str.parse().ok()?;
        let val_start = i + 4;
        let val_end = val_start.checked_add(len)?;
        if val_end > bytes.len() {
            return None;
        }
        let val = input.get(val_start..val_end)?;
        out.push((tag, val));
        i = val_end;
    }
    if out.is_empty() { None } else { Some(out) }
}

/// Parses NAPAS VietQR EMVCo payload (Tag 00 = "01", Tag 38 subtag 00 = "A000000727").
pub fn parse_vietqr(raw: &str) -> Option<VietQrInfo> {
    let trimmed = clean_qr_text(raw);
    if !trimmed.starts_with("000201") {
        return None;
    }
    let root = parse_emv_tlv(&trimmed)?;

    // Verify EMVCo CRC-16/CCITT-FALSE when Tag 63 is present at the end.
    if let Some((last_tag, last_val)) = root.last()
        && *last_tag == "63"
        && last_val.len() == 4
    {
        let payload_without_crc = &trimmed[..trimmed.len() - 4];
        let expected = format!("{:04X}", crc16_ccitt_false(payload_without_crc.as_bytes()));
        if !last_val.eq_ignore_ascii_case(&expected) {
            return None;
        }
    }

    let tag38 = root.iter().find(|(t, _)| *t == "38").map(|(_, v)| *v)?;
    let merchant_tlv = parse_emv_tlv(tag38)?;
    let aid = merchant_tlv.iter().find(|(t, _)| *t == "00").map(|(_, v)| *v)?;
    if !aid.eq_ignore_ascii_case("A000000727") {
        return None;
    }

    let beneficiary_raw = merchant_tlv.iter().find(|(t, _)| *t == "01").map(|(_, v)| *v)?;
    let beneficiary_tlv = parse_emv_tlv(beneficiary_raw)?;
    let bank_bin = beneficiary_tlv
        .iter()
        .find(|(t, _)| *t == "00")
        .map(|(_, v)| (*v).to_string())?;
    let account_number = beneficiary_tlv
        .iter()
        .find(|(t, _)| *t == "01")
        .map(|(_, v)| (*v).to_string())?;
    if bank_bin.is_empty() || account_number.is_empty() {
        return None;
    }

    let service_code = merchant_tlv
        .iter()
        .find(|(t, _)| *t == "02")
        .map(|(_, v)| (*v).to_string())
        .filter(|s| !s.is_empty());
    let amount = root
        .iter()
        .find(|(t, _)| *t == "54")
        .map(|(_, v)| (*v).to_string())
        .filter(|s| !s.is_empty());
    let memo = root
        .iter()
        .find(|(t, _)| *t == "62")
        .and_then(|(_, v)| parse_emv_tlv(v))
        .and_then(|sub| {
            sub.into_iter()
                .find(|(t, _)| *t == "08")
                .map(|(_, v)| v.to_string())
        })
        .filter(|s| !s.is_empty());

    Some(VietQrInfo {
        bank_bin,
        account_number,
        service_code,
        amount,
        memo,
        raw: trimmed,
    })
}

fn unescape_wifi_field(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    let mut chars = raw.chars();
    while let Some(ch) = chars.next() {
        if ch == '\\' {
            if let Some(next) = chars.next() {
                out.push(next);
            } else {
                out.push('\\');
            }
        } else {
            out.push(ch);
        }
    }
    out
}

/// Parses standard Wi-Fi QR payloads (`WIFI:T:WPA;S:MyNet;P:Secret;H:false;;`).
pub fn parse_wifi_qr(raw: &str) -> Option<WifiQrInfo> {
    let trimmed = clean_qr_text(raw);
    let body = strip_prefix_ci(&trimmed, "WIFI:")?;
    let mut ssid = String::new();
    let mut password = String::new();
    let mut security = String::new();
    let mut hidden = false;

    let mut token = String::new();
    let mut escaped = false;
    let mut parts = Vec::new();
    for ch in body.chars() {
        if escaped {
            token.push('\\');
            token.push(ch);
            escaped = false;
        } else if ch == '\\' {
            escaped = true;
        } else if ch == ';' {
            if !token.is_empty() {
                parts.push(std::mem::take(&mut token));
            }
        } else {
            token.push(ch);
        }
    }
    if !token.is_empty() {
        parts.push(token);
    }

    for part in parts {
        if let Some((key, val)) = part.split_once(':') {
            match key.to_ascii_uppercase().as_str() {
                "S" => ssid = unescape_wifi_field(val),
                "P" => password = unescape_wifi_field(val),
                "T" => security = unescape_wifi_field(val),
                "H" => hidden = val.eq_ignore_ascii_case("true") || val == "1",
                _ => {}
            }
        }
    }
    if ssid.is_empty() {
        return None;
    }
    if security.is_empty() {
        security = if password.is_empty() {
            "nopass".to_string()
        } else {
            "WPA".to_string()
        };
    }
    Some(WifiQrInfo {
        ssid,
        password,
        security,
        hidden,
        raw: trimmed,
    })
}

fn parse_phone_qr(trimmed: &str) -> Option<String> {
    let candidate = strip_prefix_ci(trimmed, "tel:")
        .map(str::trim)
        .unwrap_or(trimmed);
    if candidate.is_empty() || candidate.contains("://") {
        return None;
    }
    let mut digits = String::new();
    let mut has_plus = false;
    for (idx, ch) in candidate.chars().enumerate() {
        if ch == '+' && idx == 0 {
            has_plus = true;
        } else if ch.is_ascii_digit() {
            digits.push(ch);
        } else if matches!(ch, ' ' | '-' | '.' | '(' | ')') {
            continue;
        } else {
            return None;
        }
    }
    if !(9..=15).contains(&digits.len()) {
        return None;
    }
    if !has_plus && !digits.starts_with('0') && !digits.starts_with("84") {
        return None;
    }
    Some(if has_plus {
        format!("+{digits}")
    } else {
        digits
    })
}

fn parse_web_url_qr(trimmed: &str) -> Option<String> {
    let candidate = strip_prefix_ci(trimmed, "URL:")
        .or_else(|| strip_prefix_ci(trimmed, "URI:"))
        .map(str::trim)
        .unwrap_or(trimmed);
    if candidate.chars().any(char::is_whitespace) {
        return None;
    }
    let normalized = if let Some(rest) = strip_prefix_ci(candidate, "https://") {
        if rest.is_empty() {
            return None;
        }
        format!("https://{rest}")
    } else {
        let rest = strip_prefix_ci(candidate, "http://")?;
        if rest.is_empty() {
            return None;
        }
        format!("http://{rest}")
    };
    Some(normalized)
}

/// Parses a Zalo user/conversation target URI (`zalo.me/<phone|username>`, `zalo://...`).
pub fn parse_zalo_user_target(raw: &str) -> Option<(Option<String>, Option<String>, Option<String>)> {
    let trimmed = clean_qr_text(raw);
    if trimmed.is_empty() {
        return None;
    }
    let lower = trimmed.to_ascii_lowercase();
    let normalized = if lower.starts_with("zalo.me/")
        || lower.starts_with("www.zalo.me/")
        || lower.starts_with("zaloapp.com/")
        || lower.starts_with("www.zaloapp.com/")
    {
        format!("https://{trimmed}")
    } else {
        trimmed
    };
    if crate::platform::normalize_group_invite_link(&normalized).is_some()
        || parse_zalo_qr_short_link(&normalized).is_some()
        || is_zalo_pc_login_qr(&normalized)
    {
        return None;
    }
    for action in crate::platform::parse_launch_action_args([normalized.as_str()]) {
        if let crate::platform::ToastAction::OpenZaloUri {
            id,
            phone,
            username,
        } = action
        {
            return Some((id, phone, username));
        }
    }
    None
}

/// Single authoritative classifier for every scanned QR payload across Lightbox and QrScanner.
pub fn classify_qr_payload(raw: &str) -> QrPayloadKind {
    let trimmed = clean_qr_text(raw);
    if trimmed.is_empty() {
        return QrPayloadKind::PlainText {
            text: String::new(),
        };
    }

    if is_zalo_pc_login_qr(&trimmed) {
        return QrPayloadKind::ZaloPcLoginQr { raw: trimmed };
    }

    if let Some(vietqr) = parse_vietqr(&trimmed) {
        return QrPayloadKind::VietQr(vietqr);
    }

    if let Some(wifi) = parse_wifi_qr(&trimmed) {
        return QrPayloadKind::Wifi(wifi);
    }

    if let Some(normalized_link) = crate::platform::normalize_group_invite_link(&trimmed) {
        return QrPayloadKind::ZaloGroupInvite {
            normalized_link,
            raw: trimmed,
        };
    }

    if let Some(short_url) = parse_zalo_qr_short_link(&trimmed) {
        return QrPayloadKind::ZaloQrShortLink { url: short_url };
    }

    if let Some((id, phone, username)) = parse_zalo_user_target(&trimmed) {
        return QrPayloadKind::ZaloUserTarget {
            id,
            phone,
            username,
            raw: trimmed,
        };
    }

    if let Some(phone) = parse_phone_qr(&trimmed) {
        return QrPayloadKind::PhoneNumber {
            phone,
            raw: trimmed,
        };
    }

    if let Some(url) = parse_web_url_qr(&trimmed) {
        return QrPayloadKind::WebUrl { url };
    }

    QrPayloadKind::PlainText { text: trimmed }
}

/// Formats a VND numeric string (e.g. `"250000"`) with thousands dots (`"250.000 ₫"`).
pub fn format_vietqr_amount(amount: &str) -> String {
    let trimmed = amount.trim();
    if trimmed.is_empty() {
        return String::new();
    }
    let (int_part, frac_part) = trimmed.split_once('.').unwrap_or((trimmed, ""));
    if !int_part.bytes().all(|b| b.is_ascii_digit()) {
        return trimmed.to_string();
    }
    let mut rev = String::with_capacity(int_part.len() + int_part.len() / 3);
    for (idx, ch) in int_part.chars().rev().enumerate() {
        if idx > 0 && idx % 3 == 0 {
            rev.push('.');
        }
        rev.push(ch);
    }
    let formatted_int: String = rev.chars().rev().collect();
    if frac_part.is_empty() || frac_part.chars().all(|c| c == '0') {
        format!("{formatted_int} ₫")
    } else {
        format!("{formatted_int},{frac_part} ₫")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    struct QrRenderStyle {
        ec: qrcode::EcLevel,
        scale: usize,
        quiet: usize,
        circular_dots: bool,
        center_logo_ratio: f32,
        dark_rgb: [u8; 3],
        bg_rgba: [u8; 4],
    }

    fn render_qr_rgba(payload: &str, style: QrRenderStyle) -> (u32, u32, Vec<u8>) {
        let QrRenderStyle {
            ec,
            scale,
            quiet,
            circular_dots,
            center_logo_ratio,
            dark_rgb,
            bg_rgba,
        } = style;
        let code = qrcode::QrCode::with_error_correction_level(payload.as_bytes(), ec)
            .expect("encode qr");
        let mod_w = code.width();
        let colors = code.to_colors();
        let grid_w = mod_w + quiet * 2;
        let w = (grid_w * scale) as u32;
        let h = w;
        let mut rgba = Vec::with_capacity((w as usize) * (h as usize) * 4);
        for _ in 0..((w as usize) * (h as usize)) {
            rgba.extend_from_slice(&bg_rgba);
        }

        let is_finder = |mx: usize, my: usize| -> bool {
            (mx < 7 && my < 7)
                || (mx >= mod_w.saturating_sub(7) && my < 7)
                || (mx < 7 && my >= mod_w.saturating_sub(7))
        };

        let center = (w as f32) * 0.5;
        let logo_r = (mod_w * scale) as f32 * center_logo_ratio * 0.5;

        for my in 0..mod_w {
            for mx in 0..mod_w {
                if colors[my * mod_w + mx] != qrcode::Color::Dark {
                    continue;
                }
                let px0 = (mx + quiet) * scale;
                let py0 = (my + quiet) * scale;
                let cx = px0 as f32 + scale as f32 * 0.5;
                let cy = py0 as f32 + scale as f32 * 0.5;
                let dot_r = (scale as f32) * 0.42;
                for dy in 0..scale {
                    for dx in 0..scale {
                        let px = px0 + dx;
                        let py = py0 + dy;
                        if circular_dots && !is_finder(mx, my) {
                            let ddx = px as f32 + 0.5 - cx;
                            let ddy = py as f32 + 0.5 - cy;
                            if ddx * ddx + ddy * ddy > dot_r * dot_r {
                                continue;
                            }
                        }
                        let idx = (py * (w as usize) + px) * 4;
                        rgba[idx] = dark_rgb[0];
                        rgba[idx + 1] = dark_rgb[1];
                        rgba[idx + 2] = dark_rgb[2];
                        rgba[idx + 3] = 255;
                    }
                }
            }
        }

        if logo_r > 1.0 {
            for py in 0..(h as usize) {
                for px in 0..(w as usize) {
                    let dx = px as f32 + 0.5 - center;
                    let dy = py as f32 + 0.5 - center;
                    let dist = (dx * dx + dy * dy).sqrt();
                    let idx = (py * (w as usize) + px) * 4;
                    if dist <= logo_r {
                        // White badge ring + dark "Zalo" center circle
                        let c = if dist <= logo_r * 0.78 { 15u8 } else { 255u8 };
                        rgba[idx] = c;
                        rgba[idx + 1] = c;
                        rgba[idx + 2] = c;
                        rgba[idx + 3] = 255;
                    }
                }
            }
        }
        (w, h, rgba)
    }

    #[test]
    fn decodes_stylized_zalo_circular_dot_qr_with_center_logo_and_blue_qr() {
        let payload = "https://zalo.me/g/zalorust_community_test_2027";
        // Stylized circular-dot QR with centered logo occlusion (Zalo community style)
        let (w, h, rgba) = render_qr_rgba(
            payload,
            QrRenderStyle {
                ec: qrcode::EcLevel::H,
                scale: 10,
                quiet: 4,
                circular_dots: true,
                center_logo_ratio: 0.22,
                dark_rgb: [0, 0, 0],
                bg_rgba: [255, 255, 255, 255],
            },
        );
        let decoded = decode_qr_from_rgba_detailed(w, h, &rgba, false)
            .expect("must decode circular-dot Zalo QR with center logo");
        assert_eq!(decoded.text, payload);
        assert!(decoded.center_norm.is_some());

        // Zalo Blue (#0068FF) QR with zero quiet zone
        let (bw, bh, brgba) = render_qr_rgba(
            payload,
            QrRenderStyle {
                ec: qrcode::EcLevel::M,
                scale: 6,
                quiet: 0,
                circular_dots: false,
                center_logo_ratio: 0.0,
                dark_rgb: [0x00, 0x68, 0xFF],
                bg_rgba: [255, 255, 255, 255],
            },
        );
        assert_eq!(decode_qr_from_rgba(bw, bh, &brgba).as_deref(), Some(payload));

        // Embedded small QR inside a 1920x1080 dark desktop screenshot
        let sw = 1920usize;
        let sh = 1080usize;
        let mut screen = vec![0x20u8; sw * sh * 4];
        for px in screen.as_chunks_mut::<4>().0 {
            px[3] = 255;
        }
        let (qw, qh, qrgba) = render_qr_rgba(
            payload,
            QrRenderStyle {
                ec: qrcode::EcLevel::M,
                scale: 5,
                quiet: 3,
                circular_dots: false,
                center_logo_ratio: 0.0,
                dark_rgb: [0, 0, 0],
                bg_rgba: [255, 255, 255, 255],
            },
        );
        let ox = 1320usize;
        let oy = 640usize;
        for y in 0..(qh as usize) {
            for x in 0..(qw as usize) {
                let sidx = ((oy + y) * sw + (ox + x)) * 4;
                let qidx = (y * (qw as usize) + x) * 4;
                screen[sidx..sidx + 4].copy_from_slice(&qrgba[qidx..qidx + 4]);
            }
        }
        assert_eq!(
            decode_qr_from_rgba(sw as u32, sh as u32, &screen).as_deref(),
            Some(payload)
        );
    }

    #[test]
    fn decodes_mirrored_webcam_qr() {
        let payload = "https://zalo.me/g/mirror_test_99";
        let (w, h, rgba) = render_qr_rgba(
            payload,
            QrRenderStyle {
                ec: qrcode::EcLevel::M,
                scale: 6,
                quiet: 4,
                circular_dots: false,
                center_logo_ratio: 0.0,
                dark_rgb: [0, 0, 0],
                bg_rgba: [255, 255, 255, 255],
            },
        );
        let mut flipped = vec![0u8; rgba.len()];
        let wu = w as usize;
        for y in 0..(h as usize) {
            for x in 0..wu {
                let src = (y * wu + x) * 4;
                let dst = (y * wu + (wu - 1 - x)) * 4;
                flipped[dst..dst + 4].copy_from_slice(&rgba[src..src + 4]);
            }
        }
        assert_eq!(
            decode_qr_from_rgba_mirrorable(w, h, &flipped).as_deref(),
            Some(payload)
        );
    }

    #[test]
    fn classifies_all_supported_qr_payload_kinds() {
        // Zalo group links (including zaloapp.com/qr/g/ and qr.zalo.me/g/)
        assert_eq!(
            classify_qr_payload("https://zaloapp.com/qr/g/abcXYZ123?src=qr"),
            QrPayloadKind::ZaloGroupInvite {
                normalized_link: "https://zalo.me/g/abcXYZ123".to_string(),
                raw: "https://zaloapp.com/qr/g/abcXYZ123?src=qr".to_string(),
            }
        );
        assert_eq!(
            classify_qr_payload("https://qr.zalo.me/g/community99"),
            QrPayloadKind::ZaloGroupInvite {
                normalized_link: "https://zalo.me/g/community99".to_string(),
                raw: "https://qr.zalo.me/g/community99".to_string(),
            }
        );

        // Zalo QR short link (user profile)
        assert_eq!(
            classify_qr_payload("https://zaloapp.com/qr/p/1a2b3c4d5e6f"),
            QrPayloadKind::ZaloQrShortLink {
                url: "https://zaloapp.com/qr/p/1a2b3c4d5e6f".to_string(),
            }
        );

        // Zalo PC Login QR (legacy and v2)
        assert!(matches!(
            classify_qr_payload("https://zaloapp.com/qr/l?tk=abc123"),
            QrPayloadKind::ZaloPcLoginQr { .. }
        ));
        assert!(matches!(
            classify_qr_payload("Z2@AbCdEfGhIjKlMnOpQrStUvWxYz"),
            QrPayloadKind::ZaloPcLoginQr { .. }
        ));

        // Zalo phone vs 19-digit numeric UID
        assert_eq!(
            classify_qr_payload("https://zalo.me/0901234567"),
            QrPayloadKind::ZaloUserTarget {
                id: None,
                phone: Some("0901234567".to_string()),
                username: None,
                raw: "https://zalo.me/0901234567".to_string(),
            }
        );
        assert_eq!(
            classify_qr_payload("https://zalo.me/1234567890123456789"),
            QrPayloadKind::ZaloUserTarget {
                id: Some("1234567890123456789".to_string()),
                phone: None,
                username: None,
                raw: "https://zalo.me/1234567890123456789".to_string(),
            }
        );

        // WiFi QR with escaped characters
        assert_eq!(
            classify_qr_payload(r"WIFI:T:WPA;S:Coffee\;Shop;P:Pass\:123;H:true;;"),
            QrPayloadKind::Wifi(WifiQrInfo {
                ssid: "Coffee;Shop".to_string(),
                password: "Pass:123".to_string(),
                security: "WPA".to_string(),
                hidden: true,
                raw: r"WIFI:T:WPA;S:Coffee\;Shop;P:Pass\:123;H:true;;".to_string(),
            })
        );

        // VietQR EMVCo with valid CRC16
        let mut body = String::from(
            "00020101021238540010A00000072701240006970436011001234567890208QRIBFTTA530370454062500005802VN62160812Tien an trua6304",
        );
        let crc = format!("{:04X}", crc16_ccitt_false(body.as_bytes()));
        body.push_str(&crc);
        assert_eq!(
            classify_qr_payload(&body),
            QrPayloadKind::VietQr(VietQrInfo {
                bank_bin: "970436".to_string(),
                account_number: "0123456789".to_string(),
                service_code: Some("QRIBFTTA".to_string()),
                amount: Some("250000".to_string()),
                memo: Some("Tien an trua".to_string()),
                raw: body.clone(),
            })
        );
        assert_eq!(format_vietqr_amount("250000"), "250.000 ₫");

        // Uppercase URL and tel:
        assert_eq!(
            classify_qr_payload("HTTPS://EXAMPLE.COM/TEST"),
            QrPayloadKind::WebUrl {
                url: "https://EXAMPLE.COM/TEST".to_string(),
            }
        );
        assert_eq!(
            classify_qr_payload("tel:+84 901-234-567"),
            QrPayloadKind::PhoneNumber {
                phone: "+84901234567".to_string(),
                raw: "tel:+84 901-234-567".to_string(),
            }
        );

        // Reject unsafe schemes as plain text
        assert_eq!(
            classify_qr_payload("javascript:alert(1)"),
            QrPayloadKind::PlainText {
                text: "javascript:alert(1)".to_string(),
            }
        );
    }
}
