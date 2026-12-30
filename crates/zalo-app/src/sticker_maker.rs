use std::collections::VecDeque;
use std::io::{BufReader, Cursor};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock};

use image::codecs::webp::{WebPDecoder, WebPEncoder};
use image::{
    DynamicImage, ExtendedColorType, GenericImageView as _, ImageDecoder as _, RgbaImage,
    imageops::FilterType,
};

pub const STICKER_MAX_DIM: u32 = 512;
pub const STICKER_PREVIEW_MAX_DIM: u32 = 256;

pub const AI_MODEL_FILENAME: &str = "birefnet-lite-512.onnx";
pub const AI_MODEL_URL: &str =
    "https://huggingface.co/shozebDev/birefnet-lite-512-onnx/resolve/main/onnx/model.onnx";
pub const AI_MODEL_SIZE_BYTES: u64 = 191_856_366;
pub const AI_MODEL_SHA256: &str =
    "23215a457640f57e4852f6fc9fd1f21761b29793b9970d09cd9f0d8e15309bcd";
pub const LEGACY_RMBG_MODEL_FILENAME: &str = "rmbg-1.4-quantized.onnx";

const AI_MODEL_DIM: u32 = 512;
const AI_MODEL_SPEC: crate::platform::ort_win::SegmentationModelSpec =
    crate::platform::ort_win::SegmentationModelSpec {
        input_name: c"input_image",
        output_name: c"output_image",
        width: AI_MODEL_DIM,
        height: AI_MODEL_DIM,
    };
const IMAGENET_MEAN: [f32; 3] = [0.485, 0.456, 0.406];
const IMAGENET_STD: [f32; 3] = [0.229, 0.224, 0.225];

#[cfg(any(windows, test))]
const EDT_INF: f32 = 1e20;
const ALPHA_TRIM_THRESHOLD: u8 = 16;
const BORDER_TRANSPARENT_ALPHA: u8 = 32;
const AI_MATTE_CACHE_CAP: usize = 2;

static ATOMIC_TMP_SEQ: AtomicU64 = AtomicU64::new(1);

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AiModelDownloadStatus {
    NotStarted,
    Downloading { downloaded: u64, total: u64 },
    Ready,
    Failed(String),
}

static AI_MODEL_STATUS: OnceLock<Mutex<AiModelDownloadStatus>> = OnceLock::new();

fn ai_model_status_lock() -> &'static Mutex<AiModelDownloadStatus> {
    AI_MODEL_STATUS.get_or_init(|| Mutex::new(AiModelDownloadStatus::NotStarted))
}

pub fn ai_model_status() -> AiModelDownloadStatus {
    ai_model_status_lock()
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .clone()
}

pub fn set_ai_model_status(status: AiModelDownloadStatus) {
    *ai_model_status_lock()
        .lock()
        .unwrap_or_else(|e| e.into_inner()) = status;
}

pub fn reset_failed_ai_model_status() {
    let mut guard = ai_model_status_lock()
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    if matches!(*guard, AiModelDownloadStatus::Failed(_)) {
        *guard = AiModelDownloadStatus::NotStarted;
    }
}

pub fn ai_model_path() -> Option<PathBuf> {
    zalo_store::peek_models_dir().map(|d| d.join(AI_MODEL_FILENAME))
}

fn file_matches_ai_model_size(path: &Path) -> bool {
    std::fs::metadata(path).is_ok_and(|meta| meta.is_file() && meta.len() == AI_MODEL_SIZE_BYTES)
}

pub fn is_ai_model_ready() -> bool {
    match ai_model_status() {
        AiModelDownloadStatus::Ready => {
            if ai_model_path().is_some_and(|p| file_matches_ai_model_size(&p)) {
                true
            } else {
                set_ai_model_status(AiModelDownloadStatus::NotStarted);
                false
            }
        }
        AiModelDownloadStatus::Downloading { .. } | AiModelDownloadStatus::Failed(_) => false,
        AiModelDownloadStatus::NotStarted => {
            let Some(path) = ai_model_path() else {
                return false;
            };
            if file_matches_ai_model_size(&path)
                && zalo_store::verify_file_sha256(&path, AI_MODEL_SHA256).unwrap_or(false)
            {
                set_ai_model_status(AiModelDownloadStatus::Ready);
                true
            } else {
                false
            }
        }
    }
}

#[derive(Debug, Clone)]
pub struct CachedAiMatte {
    pub width: u32,
    pub height: u32,
    pub alpha: Vec<f32>,
    pub logits: Option<Vec<f32>>,
}

type MatteCacheQueue = VecDeque<(u64, Arc<CachedAiMatte>)>;

static AI_MATTE_CACHE: OnceLock<Mutex<MatteCacheQueue>> = OnceLock::new();

fn ai_matte_cache_lock() -> &'static Mutex<MatteCacheQueue> {
    AI_MATTE_CACHE.get_or_init(|| Mutex::new(VecDeque::with_capacity(AI_MATTE_CACHE_CAP)))
}

pub fn release_ai_segmentation_resources() {
    if let Some(cache) = AI_MATTE_CACHE.get() {
        cache.lock().unwrap_or_else(|e| e.into_inner()).clear();
    }
    crate::platform::ort_win::release_cached_session();
}

fn fnv1a_update(hash: &mut u64, bytes: &[u8]) {
    const FNV_PRIME: u64 = 0x0000_0100_0000_01B3;
    for &b in bytes {
        *hash ^= u64::from(b);
        *hash = hash.wrapping_mul(FNV_PRIME);
    }
}

fn image_fingerprint(img: &DynamicImage) -> u64 {
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    let (w, h) = (img.width(), img.height());
    fnv1a_update(&mut hash, &w.to_le_bytes());
    fnv1a_update(&mut hash, &h.to_le_bytes());
    fnv1a_update(&mut hash, &[img.color().channel_count()]);
    fnv1a_update(&mut hash, &img.color().bits_per_pixel().to_le_bytes());
    if w == 0 || h == 0 {
        return hash;
    }

    const GRID: u32 = 16;
    let gx_max = w.min(GRID);
    let gy_max = h.min(GRID);
    for gy in 0..gy_max {
        let y = if gy_max > 1 {
            (gy * (h - 1)) / (gy_max - 1)
        } else {
            0
        };
        for gx in 0..gx_max {
            let x = if gx_max > 1 {
                (gx * (w - 1)) / (gx_max - 1)
            } else {
                0
            };
            fnv1a_update(&mut hash, &img.get_pixel(x, y).0);
        }
    }
    hash
}

pub fn image_has_transparent_border(img: &DynamicImage) -> bool {
    if !img.color().has_alpha() {
        return false;
    }
    let (w, h) = (img.width(), img.height());
    if w == 0 || h == 0 {
        return false;
    }

    let mut total = 0usize;
    let mut transparent = 0usize;
    for_each_border_coord(w, h, |x, y| {
        total += 1;
        if img.get_pixel(x, y).0[3] < BORDER_TRANSPARENT_ALPHA {
            transparent += 1;
        }
    });
    total > 0 && transparent * 100 >= total * 8
}

#[inline]
fn sigmoid_clamped(z: f32) -> f32 {
    if !z.is_finite() {
        0.0
    } else {
        1.0 / (1.0 + (-z.clamp(-40.0, 40.0)).exp())
    }
}

pub fn infer_ai_background_matte(img: &DynamicImage) -> anyhow::Result<Arc<CachedAiMatte>> {
    if img.width() == 0 || img.height() == 0 {
        return Err(anyhow::anyhow!("Ảnh sticker nguồn có kích thước bằng 0"));
    }

    let fp = image_fingerprint(img);
    {
        let mut cache = ai_matte_cache_lock()
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        if let Some(pos) = cache.iter().position(|(key, _)| *key == fp)
            && let Some(entry) = cache.remove(pos)
        {
            let hit = Arc::clone(&entry.1);
            cache.push_back(entry);
            return Ok(hit);
        }
    }

    if !is_ai_model_ready() {
        return Err(anyhow::anyhow!("Mô hình tách nền AI chưa sẵn sàng"));
    }
    if !crate::platform::ort_win::is_onnxruntime_available() {
        return Err(anyhow::anyhow!("ONNX Runtime chưa khả dụng trên hệ thống"));
    }
    let model_path = ai_model_path()
        .ok_or_else(|| anyhow::anyhow!("Không xác định được thư mục lưu mô hình AI"))?;

    let rgb = if (img.width(), img.height()) == (AI_MODEL_DIM, AI_MODEL_DIM) {
        img.to_rgb8()
    } else {
        img.resize_exact(AI_MODEL_DIM, AI_MODEL_DIM, FilterType::Triangle)
            .to_rgb8()
    };

    const PLANE_LEN: usize = (AI_MODEL_DIM as usize) * (AI_MODEL_DIM as usize);
    let mut nchw = vec![0.0_f32; 3 * PLANE_LEN];
    let (r_plane, gb_planes) = nchw.split_at_mut(PLANE_LEN);
    let (g_plane, b_plane) = gb_planes.split_at_mut(PLANE_LEN);
    let inv_std = [
        1.0 / IMAGENET_STD[0],
        1.0 / IMAGENET_STD[1],
        1.0 / IMAGENET_STD[2],
    ];
    for (i, px) in rgb.as_raw().as_chunks::<3>().0.iter().enumerate() {
        r_plane[i] = (f32::from(px[0]) / 255.0 - IMAGENET_MEAN[0]) * inv_std[0];
        g_plane[i] = (f32::from(px[1]) / 255.0 - IMAGENET_MEAN[1]) * inv_std[1];
        b_plane[i] = (f32::from(px[2]) / 255.0 - IMAGENET_MEAN[2]) * inv_std[2];
    }

    let logits = crate::platform::ort_win::run_segmentation_matte(&model_path, &AI_MODEL_SPEC, &nchw)?;
    if logits.len() != PLANE_LEN {
        return Err(anyhow::anyhow!(
            "Kích thước mặt nạ AI không hợp lệ: {}",
            logits.len()
        ));
    }

    let alpha: Vec<f32> = logits.iter().map(|&z| sigmoid_clamped(z)).collect();

    let matte = Arc::new(CachedAiMatte {
        width: AI_MODEL_DIM,
        height: AI_MODEL_DIM,
        alpha,
        logits: Some(logits),
    });

    let mut cache = ai_matte_cache_lock()
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    if let Some(pos) = cache.iter().position(|(key, _)| *key == fp) {
        cache.remove(pos);
    }
    while cache.len() >= AI_MATTE_CACHE_CAP {
        cache.pop_front();
    }
    cache.push_back((fp, Arc::clone(&matte)));

    Ok(matte)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum StickerCutoutMode {
    #[default]
    AutoBackground,
    RoundedSquare,
    Circle,
    KeepOriginal,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum StickerTextPosition {
    #[default]
    Bottom,
    Top,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum StickerRefinementKind {
    EraseBackground,
    KeepForeground,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct StickerRefinementPoint {
    pub x: f32,
    pub y: f32,
    pub kind: StickerRefinementKind,
}

#[derive(Debug, Clone, PartialEq)]
pub struct StickerBuildOptions {
    pub cutout_mode: StickerCutoutMode,
    pub bg_tolerance: u8,
    pub padding_px: u8,
    pub caption_text: String,
    pub caption_pos: StickerTextPosition,
    pub refinement_points: Vec<StickerRefinementPoint>,
}

impl Default for StickerBuildOptions {
    fn default() -> Self {
        Self {
            cutout_mode: StickerCutoutMode::AutoBackground,
            bg_tolerance: 28,
            padding_px: 10,
            caption_text: String::new(),
            caption_pos: StickerTextPosition::Bottom,
            refinement_points: Vec::new(),
        }
    }
}

#[derive(Debug, Clone)]
pub struct StickerRenderOutput {
    pub width: u32,
    pub height: u32,
    pub rgba: Vec<u8>,
    pub work_size: (u32, u32),
    pub trim_bbox: (u32, u32, u32, u32),
    pub subj_rect: (u32, u32, u32, u32),
}

struct CaptionBitmap {
    w: u32,
    h: u32,
    rgba: Vec<u8>,
}

/// Returns `true` if `path` points to a readable animated WebP bitstream.
pub fn is_animated_webp_file(path: &Path) -> bool {
    let Ok(file) = std::fs::File::open(path) else {
        return false;
    };
    WebPDecoder::new(BufReader::new(file)).is_ok_and(|d| d.has_animation())
}

/// Processes `img` according to `opts` and optional `ai_matte`, returning full render metrics.
pub fn build_sticker_rgba_with_matte(
    img: &DynamicImage,
    opts: &StickerBuildOptions,
    max_dim: u32,
    ai_matte: Option<&CachedAiMatte>,
) -> anyhow::Result<StickerRenderOutput> {
    let (src_w, src_h) = (img.width(), img.height());
    if src_w == 0 || src_h == 0 {
        return Err(anyhow::anyhow!("Ảnh sticker nguồn có kích thước bằng 0"));
    }
    if max_dim == 0 {
        return Err(anyhow::anyhow!("Kích thước tối đa của sticker không hợp lệ"));
    }

    let target_max = max_dim.min(STICKER_MAX_DIM);
    let scale = target_max as f32 / STICKER_MAX_DIM as f32;
    let filter = if target_max <= STICKER_PREVIEW_MAX_DIM {
        FilterType::Triangle
    } else {
        FilterType::Lanczos3
    };

    let (w512, h512) = fit_dimensions_preserving_aspect(src_w, src_h, STICKER_MAX_DIM, STICKER_MAX_DIM);
    let (work_w, work_h) = if target_max < STICKER_MAX_DIM {
        (
            ((w512 as f32) * scale).round().clamp(1.0, target_max as f32) as u32,
            ((h512 as f32) * scale).round().clamp(1.0, target_max as f32) as u32,
        )
    } else {
        (w512, h512)
    };

    let mut work_rgba = if (work_w, work_h) != (src_w, src_h) {
        img.resize_exact(work_w, work_h, filter).into_rgba8()
    } else {
        img.to_rgba8()
    };

    match opts.cutout_mode {
        StickerCutoutMode::KeepOriginal => {}
        StickerCutoutMode::AutoBackground => {
            if let Some(matte) = ai_matte {
                apply_ai_matte_to_rgba(
                    &mut work_rgba,
                    matte,
                    opts.bg_tolerance,
                    &opts.refinement_points,
                );
            } else {
                apply_auto_background_cutout(
                    &mut work_rgba,
                    opts.bg_tolerance,
                    &opts.refinement_points,
                );
            }
        }
        StickerCutoutMode::RoundedSquare => {
            apply_rounded_square_mask(&mut work_rgba);
        }
        StickerCutoutMode::Circle => {
            work_rgba = apply_circle_crop_and_mask(&work_rgba);
        }
    }

    let work_size = work_rgba.dimensions();
    let (trimmed, trim_bbox) = trim_transparent_bbox_with_rect(&work_rgba);

    let scaled_padding = (f32::from(opts.padding_px) * scale).max(0.0);
    let pad_i = scaled_padding.round() as u32;
    let margin_x = pad_i;
    let margin_top = pad_i;
    let margin_bottom = pad_i;

    let caption = render_caption_bitmap(opts.caption_text.trim(), target_max, scale);
    let cap_gap = if caption.is_some() {
        (6.0 * scale).round().max(2.0) as u32
    } else {
        0
    };
    let cap_outer_pad = if caption.is_some() {
        pad_i.clamp(4, 16)
    } else {
        0
    };
    let cap_pad_x = if caption.is_some() {
        (6.0 * scale).round().max(2.0) as u32
    } else {
        0
    };

    let avail_w = target_max.saturating_sub(margin_x * 2).max(1);
    let non_subj_h = match (caption.as_ref(), opts.caption_pos) {
        (None, _) => margin_top + margin_bottom,
        (Some(cap), StickerTextPosition::Bottom) => margin_top + cap_gap + cap.h + cap_outer_pad,
        (Some(cap), StickerTextPosition::Top) => cap_outer_pad + cap.h + cap_gap + margin_bottom,
    };
    let avail_h = target_max.saturating_sub(non_subj_h).max(1);

    let placed = if trimmed.width() > avail_w || trimmed.height() > avail_h {
        let (pw, ph) =
            fit_dimensions_preserving_aspect(trimmed.width(), trimmed.height(), avail_w, avail_h);
        image::imageops::resize(&trimmed, pw, ph, filter)
    } else {
        trimmed
    };

    let subj_req_w = placed.width() + margin_x * 2;
    let cap_req_w = caption.as_ref().map_or(0, |c| c.w + cap_pad_x * 2);
    let canvas_w = subj_req_w.max(cap_req_w).clamp(1, target_max);

    let (canvas_h, subj_y, cap_y) = match (caption.as_ref(), opts.caption_pos) {
        (None, _) => {
            let h = (placed.height() + margin_top + margin_bottom).clamp(1, target_max);
            let sy = margin_top.min(h.saturating_sub(placed.height()));
            (h, sy, 0)
        }
        (Some(cap), StickerTextPosition::Bottom) => {
            let sy = margin_top.min(target_max.saturating_sub(placed.height()));
            let raw_cy = sy + placed.height() + cap_gap;
            let h = (raw_cy + cap.h + cap_outer_pad).clamp(1, target_max);
            let cy = raw_cy.min(h.saturating_sub(cap.h));
            (h, sy, cy)
        }
        (Some(cap), StickerTextPosition::Top) => {
            let cy = cap_outer_pad.min(target_max.saturating_sub(cap.h));
            let sy = (cy + cap.h + cap_gap).min(target_max.saturating_sub(placed.height()));
            let h = (sy + placed.height() + margin_bottom).clamp(1, target_max);
            (h, sy, cy)
        }
    };

    let subj_x = canvas_w.saturating_sub(placed.width()) / 2;
    let subj_rect = (subj_x, subj_y, placed.width(), placed.height());
    let mut subj_buf = vec![0u8; (canvas_w as usize) * (canvas_h as usize) * 4];
    blit_rgba(&placed, &mut subj_buf, canvas_w, canvas_h, subj_x, subj_y);

    let mut out_buf = subj_buf;

    if let Some(cap) = caption {
        let cap_x = canvas_w.saturating_sub(cap.w) / 2;
        composite_rgba_over(
            &cap.rgba,
            cap.w,
            cap.h,
            &mut out_buf,
            canvas_w,
            canvas_h,
            cap_x,
            cap_y,
        );
    }

    Ok(StickerRenderOutput {
        width: canvas_w,
        height: canvas_h,
        rgba: out_buf,
        work_size,
        trim_bbox,
        subj_rect,
    })
}

/// Processes `img` according to `opts` and returns `(width, height, rgba8)` bounded by `max_dim`.
pub fn build_sticker_rgba_from_image(
    img: &DynamicImage,
    opts: &StickerBuildOptions,
    max_dim: u32,
) -> anyhow::Result<(u32, u32, Vec<u8>)> {
    let out = build_sticker_rgba_with_matte(img, opts, max_dim, None)?;
    Ok((out.width, out.height, out.rgba))
}

/// Encodes an RGBA8 buffer into lossless WebP bytes.
pub fn encode_rgba_to_webp(rgba: &[u8], w: u32, h: u32) -> anyhow::Result<Vec<u8>> {
    if w == 0 || h == 0 {
        return Err(anyhow::anyhow!("Kích thước ảnh WebP không hợp lệ"));
    }
    let expected = (w as usize)
        .checked_mul(h as usize)
        .and_then(|px| px.checked_mul(4))
        .ok_or_else(|| anyhow::anyhow!("Kích thước bộ đệm RGBA bị tràn"))?;
    if rgba.len() != expected {
        return Err(anyhow::anyhow!(
            "Độ dài dữ liệu RGBA không khớp kích thước ({} != {})",
            rgba.len(),
            expected
        ));
    }

    let mut out = Vec::new();
    WebPEncoder::new_lossless(&mut out)
        .encode(rgba, w, h, ExtendedColorType::Rgba8)
        .map_err(|e| anyhow::anyhow!("Không mã hóa được ảnh WebP: {e}"))?;
    Ok(out)
}

/// Builds a custom sticker `.webp` file at `out_path` from `src_path` using `opts`.
pub fn build_custom_sticker_file(
    src_path: &Path,
    out_path: &Path,
    opts: &StickerBuildOptions,
) -> anyhow::Result<(u32, u32)> {
    if !src_path.is_file() {
        return Err(anyhow::anyhow!(
            "Không tìm thấy tệp ảnh nguồn: {}",
            src_path.display()
        ));
    }

    let passthrough_animated = opts.cutout_mode == StickerCutoutMode::KeepOriginal
        && opts.caption_text.trim().is_empty()
        && is_animated_webp_file(src_path);

    if passthrough_animated {
        let bytes = std::fs::read(src_path)
            .map_err(|e| anyhow::anyhow!("Không đọc được ảnh WebP động nguồn: {e}"))?;
        let decoder = WebPDecoder::new(Cursor::new(&bytes))
            .map_err(|e| anyhow::anyhow!("Không đọc được kích thước WebP động: {e}"))?;
        let (w, h) = decoder.dimensions();
        if w == 0 || h == 0 {
            return Err(anyhow::anyhow!("Ảnh sticker WebP động có kích thước bằng 0"));
        }
        write_bytes_atomic(out_path, &bytes)?;
        return Ok((w, h));
    }

    let img = image::open(src_path)
        .map_err(|e| anyhow::anyhow!("Không mở được ảnh tạo sticker: {e}"))?;
    let ai_matte = if opts.cutout_mode == StickerCutoutMode::AutoBackground
        && !image_has_transparent_border(&img)
        && is_ai_model_ready()
        && crate::platform::ort_win::is_onnxruntime_available()
    {
        infer_ai_background_matte(&img).ok()
    } else {
        None
    };
    let rendered =
        build_sticker_rgba_with_matte(&img, opts, STICKER_MAX_DIM, ai_matte.as_deref())?;
    let webp_bytes = encode_rgba_to_webp(&rendered.rgba, rendered.width, rendered.height)?;
    write_bytes_atomic(out_path, &webp_bytes)?;
    Ok((rendered.width, rendered.height))
}

fn write_bytes_atomic(out_path: &Path, bytes: &[u8]) -> anyhow::Result<()> {
    let parent = out_path.parent().filter(|p| !p.as_os_str().is_empty());
    if let Some(dir) = parent {
        std::fs::create_dir_all(dir)
            .map_err(|e| anyhow::anyhow!("Không tạo được thư mục lưu sticker: {e}"))?;
    }

    let file_name = out_path
        .file_name()
        .and_then(|n| n.to_str())
        .filter(|s| !s.is_empty())
        .unwrap_or("sticker.webp");
    let seq = ATOMIC_TMP_SEQ.fetch_add(1, Ordering::Relaxed);
    let tmp_name = format!(".{file_name}.{}.{seq}.tmp", std::process::id());
    let tmp_path = match parent {
        Some(dir) => dir.join(tmp_name),
        None => Path::new(".").join(tmp_name),
    };

    if let Err(err) = std::fs::write(&tmp_path, bytes) {
        let _ = std::fs::remove_file(&tmp_path);
        return Err(anyhow::anyhow!("Không ghi được tệp sticker tạm: {err}"));
    }
    if let Err(err) = std::fs::rename(&tmp_path, out_path) {
        let _ = std::fs::remove_file(&tmp_path);
        return Err(anyhow::anyhow!("Không lưu được tệp sticker WebP: {err}"));
    }
    Ok(())
}

fn fit_dimensions_preserving_aspect(src_w: u32, src_h: u32, max_w: u32, max_h: u32) -> (u32, u32) {
    if src_w == 0 || src_h == 0 || max_w == 0 || max_h == 0 {
        return (1, 1);
    }
    if src_w <= max_w && src_h <= max_h {
        return (src_w, src_h);
    }
    let ratio = (max_w as f64 / src_w as f64).min(max_h as f64 / src_h as f64);
    let out_w = ((src_w as f64 * ratio).round() as u32).clamp(1, max_w);
    let out_h = ((src_h as f64 * ratio).round() as u32).clamp(1, max_h);
    (out_w, out_h)
}

fn for_each_border_coord(w: u32, h: u32, mut f: impl FnMut(u32, u32)) {
    if w == 0 || h == 0 {
        return;
    }
    for x in 0..w {
        f(x, 0);
        if h > 1 {
            f(x, h - 1);
        }
    }
    if h > 2 {
        for y in 1..(h - 1) {
            f(0, y);
            if w > 1 {
                f(w - 1, y);
            }
        }
    }
}

fn collect_border_coords(w: u32, h: u32) -> Vec<(u32, u32)> {
    if w == 0 || h == 0 {
        return Vec::new();
    }
    let mut coords = Vec::with_capacity(((w + h) * 2) as usize);
    for_each_border_coord(w, h, |x, y| coords.push((x, y)));
    coords
}

fn rgba_has_transparent_border(rgba: &RgbaImage) -> bool {
    let (w, h) = rgba.dimensions();
    if w == 0 || h == 0 {
        return false;
    }
    let mut total = 0usize;
    let mut transparent = 0usize;
    for_each_border_coord(w, h, |x, y| {
        total += 1;
        if rgba.get_pixel(x, y).0[3] < BORDER_TRANSPARENT_ALPHA {
            transparent += 1;
        }
    });
    total > 0 && transparent * 100 >= total * 8
}

fn map_seed_point(w: u32, h: u32, nx: f32, ny: f32) -> (u32, u32) {
    let fx = if nx.is_finite() { nx.clamp(0.0, 1.0) } else { 0.5 };
    let fy = if ny.is_finite() { ny.clamp(0.0, 1.0) } else { 0.5 };
    let max_x = w.saturating_sub(1);
    let max_y = h.saturating_sub(1);
    let sx = ((fx * max_x as f32).round() as u32).min(max_x);
    let sy = ((fy * max_y as f32).round() as u32).min(max_y);
    (sx, sy)
}

#[inline]
fn srgb_to_linear(u: f64) -> f64 {
    if u <= 0.04045 {
        u / 12.92
    } else {
        ((u + 0.055) / 1.055).powf(2.4)
    }
}

#[inline]
fn lab_f(t: f64) -> f64 {
    const EPSILON: f64 = 216.0 / 24_389.0;
    const KAPPA_DIV_116: f64 = 24_389.0 / (27.0 * 116.0);
    if t > EPSILON {
        t.cbrt()
    } else {
        KAPPA_DIV_116 * t + (16.0 / 116.0)
    }
}

fn rgb_to_lab(rgb: [u8; 3]) -> [f32; 3] {
    let r = srgb_to_linear(f64::from(rgb[0]) / 255.0);
    let g = srgb_to_linear(f64::from(rgb[1]) / 255.0);
    let b = srgb_to_linear(f64::from(rgb[2]) / 255.0);

    let x = 0.412_456_4 * r + 0.357_576_1 * g + 0.180_437_5 * b;
    let y = 0.212_672_9 * r + 0.715_152_2 * g + 0.072_175_0 * b;
    let z = 0.019_333_9 * r + 0.119_192_0 * g + 0.950_304_1 * b;

    let fx = lab_f(x / 0.95047);
    let fy = lab_f(y);
    let fz = lab_f(z / 1.08883);

    [
        (116.0 * fy - 16.0) as f32,
        (500.0 * (fx - fy)) as f32,
        (200.0 * (fy - fz)) as f32,
    ]
}

#[inline]
fn lab_distance(a: [f32; 3], b: [f32; 3]) -> f32 {
    let dl = a[0] - b[0];
    let da = a[1] - b[1];
    let db = a[2] - b[2];
    (dl * dl + da * da + db * db).sqrt()
}

#[inline]
fn min_palette_lab_dist(lab: [f32; 3], palette: &[[f32; 3]]) -> f32 {
    palette
        .iter()
        .map(|&c| lab_distance(lab, c))
        .fold(f32::INFINITY, f32::min)
}

fn dilate_color_field(
    col: &mut [[f32; 3]],
    valid: &mut [bool],
    w: u32,
    h: u32,
    passes: usize,
) {
    let wu = w as usize;
    let wi = w as isize;
    let hi = h as isize;
    let mut next_col = col.to_vec();
    let mut next_valid = valid.to_vec();

    for _ in 0..passes {
        let mut changed = false;
        for y in 0..h {
            for x in 0..w {
                let idx = (y as usize) * wu + (x as usize);
                if valid[idx] {
                    continue;
                }
                let mut sum = [0.0_f32; 3];
                let mut w_sum = 0.0_f32;
                for dy in -1isize..=1 {
                    let ny = y as isize + dy;
                    if ny < 0 || ny >= hi {
                        continue;
                    }
                    for dx in -1isize..=1 {
                        if dx == 0 && dy == 0 {
                            continue;
                        }
                        let nx = x as isize + dx;
                        if nx < 0 || nx >= wi {
                            continue;
                        }
                        let nidx = (ny as usize) * wu + (nx as usize);
                        if valid[nidx] {
                            let weight = if dx == 0 || dy == 0 {
                                1.0
                            } else {
                                std::f32::consts::FRAC_1_SQRT_2
                            };
                            sum[0] += col[nidx][0] * weight;
                            sum[1] += col[nidx][1] * weight;
                            sum[2] += col[nidx][2] * weight;
                            w_sum += weight;
                        }
                    }
                }
                if w_sum > 0.0 {
                    next_col[idx] = [sum[0] / w_sum, sum[1] / w_sum, sum[2] / w_sum];
                    next_valid[idx] = true;
                    changed = true;
                }
            }
        }
        col.copy_from_slice(&next_col);
        valid.copy_from_slice(&next_valid);
        if !changed {
            break;
        }
    }
}

fn decontaminate_foreground_edges_with_source(
    rgba: &mut RgbaImage,
    orig_rgba: Option<&[u8]>,
    solid_threshold: u8,
    bg_threshold: u8,
) {
    let (w, h) = rgba.dimensions();
    let total = (w as usize).saturating_mul(h as usize);
    if w == 0 || h == 0 || total == 0 {
        return;
    }

    let mut fg_col = vec![[0.0_f32; 3]; total];
    let mut fg_valid = vec![false; total];
    for (idx, px) in rgba.as_raw().as_chunks::<4>().0.iter().enumerate() {
        if px[3] >= solid_threshold {
            fg_col[idx] = [f32::from(px[0]), f32::from(px[1]), f32::from(px[2])];
            fg_valid[idx] = true;
        }
    }
    dilate_color_field(&mut fg_col, &mut fg_valid, w, h, 6);

    let mut bg_col = vec![[0.0_f32; 3]; total];
    let mut bg_valid = vec![false; total];
    let mut has_bg_samples = false;
    if let Some(orig) = orig_rgba
        && orig.len() == total * 4
    {
        for ((idx, cur_px), src_px) in rgba
            .as_raw()
            .as_chunks::<4>()
            .0
            .iter()
            .enumerate()
            .zip(orig.as_chunks::<4>().0.iter())
        {
            if cur_px[3] <= bg_threshold && src_px[3] >= BORDER_TRANSPARENT_ALPHA {
                bg_col[idx] = [
                    f32::from(src_px[0]),
                    f32::from(src_px[1]),
                    f32::from(src_px[2]),
                ];
                bg_valid[idx] = true;
                has_bg_samples = true;
            }
        }
        if has_bg_samples {
            dilate_color_field(&mut bg_col, &mut bg_valid, w, h, 6);
        }
    }

    let solid_f = f32::from(solid_threshold.max(1));
    for (idx, px) in rgba.as_mut().as_chunks_mut::<4>().0.iter_mut().enumerate() {
        let a = px[3];
        if a == 0 {
            *px = [0, 0, 0, 0];
            continue;
        }
        if a >= solid_threshold {
            continue;
        }

        let af = f32::from(a) / 255.0;
        let has_fg = fg_valid[idx];
        let has_bg = has_bg_samples && bg_valid[idx];
        if !has_fg && !has_bg {
            continue;
        }

        let unmix_channel = |c: usize| -> f32 {
            let obs = f32::from(px[c]);
            ((obs - (1.0 - af) * bg_col[idx][c]) / af.max(0.12)).clamp(0.0, 255.0)
        };

        let f_est = match (has_fg, has_bg) {
            (true, true) => {
                let w_unmix = ((af - 0.15) / 0.40).clamp(0.0, 1.0);
                let inv_u = 1.0 - w_unmix;
                [
                    fg_col[idx][0] * inv_u + unmix_channel(0) * w_unmix,
                    fg_col[idx][1] * inv_u + unmix_channel(1) * w_unmix,
                    fg_col[idx][2] * inv_u + unmix_channel(2) * w_unmix,
                ]
            }
            (true, false) => fg_col[idx],
            (false, true) => [unmix_channel(0), unmix_channel(1), unmix_channel(2)],
            (false, false) => unreachable!(),
        };

        let blend = if has_bg {
            let taper_start = (solid_f - 28.0).max(1.0);
            if f32::from(a) <= taper_start {
                0.96
            } else {
                ((solid_f - f32::from(a)) / (solid_f - taper_start).max(1.0)).clamp(0.0, 1.0) * 0.96
            }
        } else {
            ((solid_f - f32::from(a)) / solid_f).clamp(0.0, 1.0) * 0.95
        };
        let inv = 1.0 - blend;
        px[0] = (f32::from(px[0]) * inv + f_est[0] * blend)
            .round()
            .clamp(0.0, 255.0) as u8;
        px[1] = (f32::from(px[1]) * inv + f_est[1] * blend)
            .round()
            .clamp(0.0, 255.0) as u8;
        px[2] = (f32::from(px[2]) * inv + f_est[2] * blend)
            .round()
            .clamp(0.0, 255.0) as u8;
    }
}

#[cfg(test)]
fn decontaminate_foreground_edges(rgba: &mut RgbaImage, solid_threshold: u8) {
    decontaminate_foreground_edges_with_source(rgba, None, solid_threshold, 16);
}

fn box_filter_f32(src: &[f32], w: usize, h: usize, r: usize) -> Vec<f32> {
    let total = w.saturating_mul(h);
    if w == 0 || h == 0 || src.len() != total {
        return Vec::new();
    }
    if r == 0 {
        return src.to_vec();
    }

    let mut tmp = vec![0.0_f32; total];
    let mut row_pref = vec![0.0_f64; w + 1];
    for y in 0..h {
        let row_off = y * w;
        row_pref[0] = 0.0;
        for x in 0..w {
            row_pref[x + 1] = row_pref[x] + f64::from(src[row_off + x]);
        }
        for x in 0..w {
            let x0 = x.saturating_sub(r);
            let x1 = (x + r).min(w - 1);
            let cnt = (x1 - x0 + 1) as f64;
            tmp[row_off + x] = ((row_pref[x1 + 1] - row_pref[x0]) / cnt) as f32;
        }
    }

    let mut col_pref = vec![0.0_f64; (h + 1) * w];
    for y in 0..h {
        let cur_off = y * w;
        let next_off = (y + 1) * w;
        for x in 0..w {
            col_pref[next_off + x] = col_pref[cur_off + x] + f64::from(tmp[cur_off + x]);
        }
    }

    let mut out = vec![0.0_f32; total];
    for y in 0..h {
        let y0 = y.saturating_sub(r);
        let y1 = (y + r).min(h - 1);
        let inv_cnt = 1.0 / ((y1 - y0 + 1) as f64);
        let p0 = y0 * w;
        let p1 = (y1 + 1) * w;
        let row_off = y * w;
        for x in 0..w {
            out[row_off + x] = ((col_pref[p1 + x] - col_pref[p0 + x]) * inv_cnt) as f32;
        }
    }
    out
}

fn guided_filter_rgb_edge_band(rgba: &RgbaImage, alpha_f: &mut [f32]) {
    let (w, h) = rgba.dimensions();
    let wu = w as usize;
    let hu = h as usize;
    let total = wu.saturating_mul(hu);
    if w < 4 || h < 4 || alpha_f.len() != total {
        return;
    }

    let mut band = vec![0.0_f32; total];
    let mut has_transition = false;
    for (b, &a) in band.iter_mut().zip(alpha_f.iter()) {
        if a > 0.01 && a < 0.99 {
            *b = 1.0;
            has_transition = true;
        }
    }
    if !has_transition {
        return;
    }

    let min_dim = w.min(h);
    let r: usize = if min_dim < 128 {
        1
    } else if min_dim <= 320 {
        2
    } else {
        3
    };
    const EPS: f32 = 2e-3;

    let mut ir = Vec::with_capacity(total);
    let mut ig = Vec::with_capacity(total);
    let mut ib = Vec::with_capacity(total);
    for px in rgba.as_raw().as_chunks::<4>().0 {
        ir.push(f32::from(px[0]) / 255.0);
        ig.push(f32::from(px[1]) / 255.0);
        ib.push(f32::from(px[2]) / 255.0);
    }

    let mul_vecs = |a: &[f32], b: &[f32]| -> Vec<f32> {
        a.iter().zip(b.iter()).map(|(&x, &y)| x * y).collect()
    };

    let mir = box_filter_f32(&ir, wu, hu, r);
    let mig = box_filter_f32(&ig, wu, hu, r);
    let mib = box_filter_f32(&ib, wu, hu, r);
    let mp = box_filter_f32(alpha_f, wu, hu, r);

    let m_rr = box_filter_f32(&mul_vecs(&ir, &ir), wu, hu, r);
    let m_rg = box_filter_f32(&mul_vecs(&ir, &ig), wu, hu, r);
    let m_rb = box_filter_f32(&mul_vecs(&ir, &ib), wu, hu, r);
    let m_gg = box_filter_f32(&mul_vecs(&ig, &ig), wu, hu, r);
    let m_gb = box_filter_f32(&mul_vecs(&ig, &ib), wu, hu, r);
    let m_bb = box_filter_f32(&mul_vecs(&ib, &ib), wu, hu, r);

    let m_rp = box_filter_f32(&mul_vecs(&ir, alpha_f), wu, hu, r);
    let m_gp = box_filter_f32(&mul_vecs(&ig, alpha_f), wu, hu, r);
    let m_bp = box_filter_f32(&mul_vecs(&ib, alpha_f), wu, hu, r);

    let mut ar = vec![0.0_f32; total];
    let mut ag = vec![0.0_f32; total];
    let mut ab = vec![0.0_f32; total];
    let mut b_coef = vec![0.0_f32; total];
    let mut contrast_w = vec![0.0_f32; total];

    for i in 0..total {
        let crr = (m_rr[i] - mir[i] * mir[i]).max(0.0) + EPS;
        let crg = m_rg[i] - mir[i] * mig[i];
        let crb = m_rb[i] - mir[i] * mib[i];
        let cgg = (m_gg[i] - mig[i] * mig[i]).max(0.0) + EPS;
        let cgb = m_gb[i] - mig[i] * mib[i];
        let cbb = (m_bb[i] - mib[i] * mib[i]).max(0.0) + EPS;

        let cov_rp = m_rp[i] - mir[i] * mp[i];
        let cov_gp = m_gp[i] - mig[i] * mp[i];
        let cov_bp = m_bp[i] - mib[i] * mp[i];

        let inv_rr = cgg * cbb - cgb * cgb;
        let inv_rg = crb * cgb - crg * cbb;
        let inv_rb = crg * cgb - crb * cgg;
        let inv_gg = crr * cbb - crb * crb;
        let inv_gb = crb * crg - crr * cgb;
        let inv_bb = crr * cgg - crg * crg;

        let det = crr * inv_rr + crg * inv_rg + crb * inv_rb;
        let safe_det = if det.abs() < 1e-12 {
            1e-12_f32.copysign(det)
        } else {
            det
        };

        let a_r = (inv_rr * cov_rp + inv_rg * cov_gp + inv_rb * cov_bp) / safe_det;
        let a_g = (inv_rg * cov_rp + inv_gg * cov_gp + inv_gb * cov_bp) / safe_det;
        let a_b = (inv_rb * cov_rp + inv_gb * cov_gp + inv_bb * cov_bp) / safe_det;

        ar[i] = a_r;
        ag[i] = a_g;
        ab[i] = a_b;
        b_coef[i] = mp[i] - a_r * mir[i] - a_g * mig[i] - a_b * mib[i];

        let var_rgb = (crr + cgg + cbb - 3.0 * EPS).max(0.0);
        contrast_w[i] = (var_rgb * 20.0).clamp(0.0, 1.0);
    }

    let mar = box_filter_f32(&ar, wu, hu, r);
    let mag = box_filter_f32(&ag, wu, hu, r);
    let mab = box_filter_f32(&ab, wu, hu, r);
    let mb = box_filter_f32(&b_coef, wu, hu, r);
    let band_dil = box_filter_f32(&band, wu, hu, r);

    for i in 0..total {
        if band_dil[i] > 1e-5 {
            let q = (mar[i] * ir[i] + mag[i] * ig[i] + mab[i] * ib[i] + mb[i]).clamp(0.0, 1.0);
            let w_blend = contrast_w[i];
            alpha_f[i] = (alpha_f[i] * (1.0 - w_blend) + q * w_blend).clamp(0.0, 1.0);
        }
    }
}

fn sample_plane_bilinear(
    plane: &[f32],
    mw: u32,
    mh: u32,
    x: u32,
    y: u32,
    dst_w: u32,
    dst_h: u32,
) -> f32 {
    let mwu = mw as usize;
    let u = (((x as f32 + 0.5) / dst_w as f32) * mw as f32 - 0.5).clamp(0.0, (mw - 1) as f32);
    let v = (((y as f32 + 0.5) / dst_h as f32) * mh as f32 - 0.5).clamp(0.0, (mh - 1) as f32);
    let x0 = u.floor() as u32;
    let y0 = v.floor() as u32;
    let x1 = (x0 + 1).min(mw - 1);
    let y1 = (y0 + 1).min(mh - 1);
    let fx = u - x0 as f32;
    let fy = v - y0 as f32;

    let r0 = (y0 as usize) * mwu;
    let r1 = (y1 as usize) * mwu;
    let v00 = plane[r0 + x0 as usize];
    let v10 = plane[r0 + x1 as usize];
    let v01 = plane[r1 + x0 as usize];
    let v11 = plane[r1 + x1 as usize];

    let top = v00 + (v10 - v00) * fx;
    let bot = v01 + (v11 - v01) * fx;
    top + (bot - top) * fy
}

fn sample_matte_prob_bilinear(
    matte: &CachedAiMatte,
    x: u32,
    y: u32,
    dst_w: u32,
    dst_h: u32,
) -> f32 {
    let expected = (matte.width as usize).saturating_mul(matte.height as usize);
    if let Some(ref logits) = matte.logits
        && logits.len() == expected
    {
        let z = sample_plane_bilinear(logits, matte.width, matte.height, x, y, dst_w, dst_h);
        sigmoid_clamped(z)
    } else {
        sample_plane_bilinear(&matte.alpha, matte.width, matte.height, x, y, dst_w, dst_h)
            .clamp(0.0, 1.0)
    }
}

fn remap_ai_alpha(p: f32, bg_tolerance: u8) -> f32 {
    let p = if p.is_finite() {
        p.clamp(0.0, 1.0)
    } else {
        0.0
    };
    if bg_tolerance == 28 {
        return ((p - 0.03) / 0.92).clamp(0.0, 1.0);
    }
    if bg_tolerance < 28 {
        let u = (28.0 - f32::from(bg_tolerance)) / 28.0;
        let low = 0.03 + u * 0.03;
        let high = 0.95 - u * 0.10;
        let gamma = 1.0 - u * 0.58;
        let norm = ((p - low) / (high - low).max(0.05)).clamp(0.0, 1.0);
        if norm <= 0.0 {
            0.0
        } else {
            norm.powf(gamma).clamp(0.0, 1.0)
        }
    } else {
        let s = (f32::from(bg_tolerance.min(80)) - 28.0) / 52.0;
        let low = 0.03 + s * 0.52;
        let high = (0.95 - s * 0.05).max(low + 0.15);
        ((p - low) / (high - low)).clamp(0.0, 1.0)
    }
}

#[allow(clippy::too_many_arguments)]
fn collect_lab_connected_region(
    rgba: &RgbaImage,
    labs: &[[f32; 3]],
    edges: &[f32],
    seed_xy: (u32, u32),
    base_tol: f32,
    max_area_pct: usize,
    mut can_visit: impl FnMut(usize) -> bool,
) -> Vec<usize> {
    let (w, h) = rgba.dimensions();
    let wu = w as usize;
    let total = wu.saturating_mul(h as usize);
    if w == 0 || h == 0 || labs.len() != total || edges.len() != total {
        return Vec::new();
    }

    let (sx, sy) = seed_xy;
    let sidx = (sy as usize) * wu + (sx as usize);
    let raw = rgba.as_raw();
    if raw[sidx * 4 + 3] < BORDER_TRANSPARENT_ALPHA || !can_visit(sidx) {
        return Vec::new();
    }
    let seed_lab = labs[sidx];

    let mut run_bfs = |tol_lab: f32| -> Vec<usize> {
        let step_tol = (tol_lab * 0.60).max(8.0);
        let mut visited = vec![false; total];
        let mut matched = Vec::new();
        let mut queue = VecDeque::new();
        visited[sidx] = true;
        queue.push_back((sx, sy, seed_lab));

        while let Some((x, y, cur_lab)) = queue.pop_front() {
            let idx = (y as usize) * wu + (x as usize);
            matched.push(idx);
            if matched.len() * 100 > total * max_area_pct {
                return matched;
            }

            let neighbors = [
                x.checked_sub(1).map(|nx| (nx, y)),
                (x + 1 < w).then_some((x + 1, y)),
                y.checked_sub(1).map(|ny| (x, ny)),
                (y + 1 < h).then_some((x, y + 1)),
            ];

            for (nx, ny) in neighbors.into_iter().flatten() {
                let nidx = (ny as usize) * wu + (nx as usize);
                if visited[nidx] || raw[nidx * 4 + 3] < BORDER_TRANSPARENT_ALPHA || !can_visit(nidx)
                {
                    continue;
                }
                let n_lab = labs[nidx];
                let d_seed = lab_distance(n_lab, seed_lab);
                let edge_ok = edges[nidx] <= 0.24 || d_seed <= 0.55 * tol_lab;
                if d_seed <= tol_lab && lab_distance(n_lab, cur_lab) <= step_tol && edge_ok {
                    visited[nidx] = true;
                    queue.push_back((nx, ny, n_lab));
                }
            }
        }
        matched
    };

    let matched = run_bfs(base_tol);
    if matched.len() * 100 <= total * max_area_pct {
        return matched;
    }
    let retry = run_bfs((base_tol * 0.45).max(5.0));
    if retry.len() * 100 <= total * max_area_pct {
        retry
    } else {
        Vec::new()
    }
}

fn apply_refinement_points_to_alpha(
    rgba: &RgbaImage,
    alpha_f: &mut [f32],
    protected_fg: &mut [bool],
    bg_tolerance: u8,
    refinement_points: &[StickerRefinementPoint],
) {
    let (w, h) = rgba.dimensions();
    let wu = w as usize;
    let total = wu.saturating_mul(h as usize);
    if w == 0 || h == 0 || alpha_f.len() != total || refinement_points.is_empty() {
        return;
    }

    let labs: Vec<[f32; 3]> = rgba
        .as_raw()
        .as_chunks::<4>()
        .0
        .iter()
        .map(|p| rgb_to_lab([p[0], p[1], p[2]]))
        .collect();
    let edges = compute_color_gradient_map(rgba);

    for pt in refinement_points {
        let seed_xy = map_seed_point(w, h, pt.x, pt.y);
        let sidx = (seed_xy.1 as usize) * wu + (seed_xy.0 as usize);
        let seed_lab = labs[sidx];
        match pt.kind {
            StickerRefinementKind::EraseBackground => {
                let base_tol = 6.0 + f32::from(bg_tolerance) * 0.85;
                let snap: Vec<f32> = alpha_f.to_vec();
                let matched = collect_lab_connected_region(
                    rgba,
                    &labs,
                    &edges,
                    seed_xy,
                    base_tol,
                    70,
                    |idx| snap[idx] >= 0.04,
                );
                if matched.is_empty() {
                    continue;
                }
                let mut erased = vec![false; total];
                for &idx in &matched {
                    alpha_f[idx] = 0.0;
                    protected_fg[idx] = false;
                    erased[idx] = true;
                }
                for &idx in &matched {
                    let x = (idx % wu) as u32;
                    let y = (idx / wu) as u32;
                    let neighbors = [
                        x.checked_sub(1).map(|nx| (nx, y)),
                        (x + 1 < w).then_some((x + 1, y)),
                        y.checked_sub(1).map(|ny| (x, ny)),
                        (y + 1 < h).then_some((x, y + 1)),
                    ];
                    for (nx, ny) in neighbors.into_iter().flatten() {
                        let nidx = (ny as usize) * wu + (nx as usize);
                        if !erased[nidx]
                            && alpha_f[nidx] > 0.0
                            && lab_distance(labs[nidx], seed_lab) <= base_tol * 1.25
                        {
                            alpha_f[nidx] *= 0.65;
                        }
                    }
                }
            }
            StickerRefinementKind::KeepForeground => {
                let base_tol = 6.0 + f32::from(bg_tolerance) * 0.75;
                let matched = collect_lab_connected_region(
                    rgba,
                    &labs,
                    &edges,
                    seed_xy,
                    base_tol,
                    65,
                    |_| true,
                );
                if matched.is_empty() {
                    continue;
                }
                let mut kept = vec![false; total];
                for &idx in &matched {
                    alpha_f[idx] = 1.0;
                    protected_fg[idx] = true;
                    kept[idx] = true;
                }
                for &idx in &matched {
                    let x = (idx % wu) as u32;
                    let y = (idx / wu) as u32;
                    let neighbors = [
                        x.checked_sub(1).map(|nx| (nx, y)),
                        (x + 1 < w).then_some((x + 1, y)),
                        y.checked_sub(1).map(|ny| (x, ny)),
                        (y + 1 < h).then_some((x, y + 1)),
                    ];
                    for (nx, ny) in neighbors.into_iter().flatten() {
                        let nidx = (ny as usize) * wu + (nx as usize);
                        if !kept[nidx]
                            && alpha_f[nidx] < 0.45
                            && rgba.as_raw()[nidx * 4 + 3] >= BORDER_TRANSPARENT_ALPHA
                            && lab_distance(labs[nidx], seed_lab) <= base_tol * 1.15
                        {
                            alpha_f[nidx] = alpha_f[nidx].max(0.45);
                        }
                    }
                }
            }
        }
    }
}

fn apply_ai_matte_to_rgba(
    rgba: &mut RgbaImage,
    matte: &CachedAiMatte,
    bg_tolerance: u8,
    refinement_points: &[StickerRefinementPoint],
) {
    let (w, h) = rgba.dimensions();
    if w == 0 || h == 0 {
        return;
    }
    if refinement_points.is_empty() && rgba_has_transparent_border(rgba) {
        return;
    }

    let expected_len = (matte.width as usize).saturating_mul(matte.height as usize);
    if matte.width == 0 || matte.height == 0 || matte.alpha.len() != expected_len {
        return;
    }

    let orig_raw = rgba.as_raw().clone();
    let total = (w as usize) * (h as usize);
    let mut alpha_f = Vec::with_capacity(total);
    for y in 0..h {
        for x in 0..w {
            let p = sample_matte_prob_bilinear(matte, x, y, w, h);
            alpha_f.push(remap_ai_alpha(p, bg_tolerance));
        }
    }

    guided_filter_rgb_edge_band(rgba, &mut alpha_f);

    let mut protected_fg = vec![false; total];
    if !refinement_points.is_empty() {
        apply_refinement_points_to_alpha(
            rgba,
            &mut alpha_f,
            &mut protected_fg,
            bg_tolerance,
            refinement_points,
        );
    }

    let mut is_bg: Vec<bool> = alpha_f
        .iter()
        .zip(protected_fg.iter())
        .map(|(&a, &prot)| !prot && a < 0.04)
        .collect();
    remove_small_foreground_islands_preserving(&mut is_bg, &protected_fg, w, h);

    for (idx, px) in rgba.as_mut().as_chunks_mut::<4>().0.iter_mut().enumerate() {
        let a = if is_bg[idx] { 0.0 } else { alpha_f[idx] };
        let alpha_u8 = (a * 255.0).round().clamp(0.0, 255.0) as u8;
        px[3] = px[3].min(alpha_u8);
    }

    decontaminate_foreground_edges_with_source(rgba, Some(&orig_raw), 235, 16);
}

fn extract_border_lab_palette(rgba: &RgbaImage) -> Vec<[f32; 3]> {
    let (w, h) = rgba.dimensions();
    if w == 0 || h == 0 {
        return Vec::new();
    }

    const EDGE_STEPS: u32 = 24;
    let mut coords = Vec::with_capacity(96);
    for s in 0..EDGE_STEPS {
        let tx = if w > 1 {
            (s * (w - 1)) / (EDGE_STEPS - 1)
        } else {
            0
        };
        coords.push((tx, 0));
        if h > 1 {
            coords.push((tx, h - 1));
        }
        if h > 2 {
            let iy = 1 + (s * (h - 3)) / (EDGE_STEPS - 1);
            coords.push((0, iy));
            if w > 1 {
                coords.push((w - 1, iy));
            }
        }
    }

    let mut opaque = Vec::with_capacity(coords.len());
    let mut all = Vec::with_capacity(coords.len());
    for &(x, y) in &coords {
        let p = rgba.get_pixel(x, y).0;
        let lab = rgb_to_lab([p[0], p[1], p[2]]);
        all.push(lab);
        if p[3] >= BORDER_TRANSPARENT_ALPHA {
            opaque.push(lab);
        }
    }

    let samples = if opaque.is_empty() { all } else { opaque };
    if samples.is_empty() {
        return Vec::new();
    }

    let mut centroids = vec![samples[0]];
    while centroids.len() < 6 {
        let mut best_lab = [0.0_f32; 3];
        let mut best_dist = -1.0_f32;
        for &s in &samples {
            let d = min_palette_lab_dist(s, &centroids);
            if d > best_dist {
                best_dist = d;
                best_lab = s;
            }
        }
        if best_dist <= 7.5 {
            break;
        }
        centroids.push(best_lab);
    }

    let k = centroids.len();
    let mut counts = vec![0usize; k];
    let mut sums = vec![[0.0_f32; 3]; k];
    for _ in 0..8 {
        counts.fill(0);
        sums.fill([0.0_f32; 3]);
        for &s in &samples {
            let mut best_idx = 0usize;
            let mut best_d = f32::INFINITY;
            for (ci, &c) in centroids.iter().enumerate() {
                let d = lab_distance(s, c);
                if d < best_d {
                    best_d = d;
                    best_idx = ci;
                }
            }
            sums[best_idx][0] += s[0];
            sums[best_idx][1] += s[1];
            sums[best_idx][2] += s[2];
            counts[best_idx] += 1;
        }
        for ((centroid, sum), &count) in centroids.iter_mut().zip(sums.iter()).zip(counts.iter()) {
            if count > 0 {
                let n = count as f32;
                *centroid = [sum[0] / n, sum[1] / n, sum[2] / n];
            }
        }
    }

    if samples.len() >= 16 {
        let filtered: Vec<[f32; 3]> = centroids
            .iter()
            .zip(counts.iter())
            .filter(|&(_, &cnt)| cnt >= 2)
            .map(|(&c, _)| c)
            .collect();
        if !filtered.is_empty() {
            return filtered;
        }
    }

    let mut kept: Vec<[f32; 3]> = centroids
        .iter()
        .zip(counts.iter())
        .filter(|&(_, &cnt)| cnt > 0)
        .map(|(&c, _)| c)
        .collect();
    if kept.is_empty() {
        kept.push(samples[0]);
    }
    kept
}

fn compute_color_gradient_map(rgba: &RgbaImage) -> Vec<f32> {
    let (w, h) = rgba.dimensions();
    let total = (w as usize).saturating_mul(h as usize);
    if w == 0 || h == 0 || total == 0 {
        return Vec::new();
    }

    let mut grad = vec![0.0_f32; total];
    if w < 3 || h < 3 {
        return grad;
    }

    let wu = w as usize;
    let raw = rgba.as_raw();
    for y in 1..(h as usize - 1) {
        let r0 = (y - 1) * wu;
        let r1 = y * wu;
        let r2 = (y + 1) * wu;
        for x in 1..(wu - 1) {
            let mut max_mag = 0.0_f32;
            for ch in 0..3usize {
                let tl = f32::from(raw[(r0 + x - 1) * 4 + ch]);
                let tc = f32::from(raw[(r0 + x) * 4 + ch]);
                let tr = f32::from(raw[(r0 + x + 1) * 4 + ch]);
                let ml = f32::from(raw[(r1 + x - 1) * 4 + ch]);
                let mr = f32::from(raw[(r1 + x + 1) * 4 + ch]);
                let bl = f32::from(raw[(r2 + x - 1) * 4 + ch]);
                let bc = f32::from(raw[(r2 + x) * 4 + ch]);
                let br = f32::from(raw[(r2 + x + 1) * 4 + ch]);
                let gx = -tl + tr - 2.0 * ml + 2.0 * mr - bl + br;
                let gy = -tl - 2.0 * tc - tr + bl + 2.0 * bc + br;
                max_mag = max_mag.max(gx.hypot(gy));
            }
            grad[r1 + x] = (max_mag / 1020.0).clamp(0.0, 1.0);
        }
    }
    grad
}

struct BgCutoutCtx<'a> {
    rgba: &'a RgbaImage,
    labs: &'a [[f32; 3]],
    edges: &'a [f32],
    border_coords: &'a [(u32, u32)],
    palette: &'a [[f32; 3]],
    protected_fg: &'a [bool],
}

fn flood_fill_background(
    ctx: &BgCutoutCtx<'_>,
    tol_lab: f32,
    step_tol: f32,
    erase_seeds: &[(u32, u32)],
) -> (Vec<bool>, usize) {
    let (w, h) = ctx.rgba.dimensions();
    let wu = w as usize;
    let total = wu * (h as usize);
    let raw = ctx.rgba.as_raw();
    let mut is_bg = vec![false; total];
    let mut queue = VecDeque::new();
    let mut bg_count = 0usize;

    let mut try_seed = |x: u32, y: u32, force: bool| {
        let idx = (y as usize) * wu + (x as usize);
        if is_bg[idx] || ctx.protected_fg[idx] {
            return;
        }
        let a = raw[idx * 4 + 3];
        if force
            || a < BORDER_TRANSPARENT_ALPHA
            || min_palette_lab_dist(ctx.labs[idx], ctx.palette) <= tol_lab
        {
            is_bg[idx] = true;
            bg_count += 1;
            queue.push_back((x, y));
        }
    };

    for &(sx, sy) in erase_seeds {
        try_seed(sx, sy, true);
    }
    for &(bx, by) in ctx.border_coords {
        try_seed(bx, by, false);
    }

    while let Some((x, y)) = queue.pop_front() {
        let cur_idx = (y as usize) * wu + (x as usize);
        let cur_opaque = raw[cur_idx * 4 + 3] >= BORDER_TRANSPARENT_ALPHA;
        let cur_lab = ctx.labs[cur_idx];

        let neighbors = [
            x.checked_sub(1).map(|nx| (nx, y)),
            (x + 1 < w).then_some((x + 1, y)),
            y.checked_sub(1).map(|ny| (x, ny)),
            (y + 1 < h).then_some((x, y + 1)),
        ];

        for (nx, ny) in neighbors.into_iter().flatten() {
            let nidx = (ny as usize) * wu + (nx as usize);
            if is_bg[nidx] || ctx.protected_fg[nidx] {
                continue;
            }
            if raw[nidx * 4 + 3] < BORDER_TRANSPARENT_ALPHA {
                is_bg[nidx] = true;
                bg_count += 1;
                queue.push_back((nx, ny));
                continue;
            }
            let n_lab = ctx.labs[nidx];
            let pal_d = min_palette_lab_dist(n_lab, ctx.palette);
            let edge_ok = ctx.edges[nidx] <= 0.14 || pal_d <= 0.55 * tol_lab;
            if pal_d <= tol_lab
                && (!cur_opaque || lab_distance(n_lab, cur_lab) <= step_tol)
                && edge_ok
            {
                is_bg[nidx] = true;
                bg_count += 1;
                queue.push_back((nx, ny));
            }
        }
    }

    (is_bg, bg_count)
}

/// Removes tiny disconnected foreground islands smaller than 0.5% of total foreground area,
/// while preserving any island containing user-protected foreground pixels.
fn remove_small_foreground_islands_preserving(
    is_bg: &mut [bool],
    protected_fg: &[bool],
    w: u32,
    h: u32,
) {
    let total = (w as usize) * (h as usize);
    if is_bg.len() != total || total == 0 {
        return;
    }

    let wu = w as usize;
    let mut visited = vec![false; total];
    let mut queue = VecDeque::new();
    let mut components: Vec<(Vec<usize>, bool)> = Vec::new();
    let mut fg_total = 0usize;

    for start_y in 0..h {
        for start_x in 0..w {
            let start_idx = (start_y as usize) * wu + (start_x as usize);
            if is_bg[start_idx] || visited[start_idx] {
                continue;
            }

            visited[start_idx] = true;
            queue.push_back((start_x, start_y));
            let mut comp = Vec::new();
            let mut has_protected = false;

            while let Some((x, y)) = queue.pop_front() {
                let idx = (y as usize) * wu + (x as usize);
                comp.push(idx);
                if protected_fg.get(idx).copied().unwrap_or(false) {
                    has_protected = true;
                }

                let neighbors = [
                    x.checked_sub(1).map(|nx| (nx, y)),
                    (x + 1 < w).then_some((x + 1, y)),
                    y.checked_sub(1).map(|ny| (x, ny)),
                    (y + 1 < h).then_some((x, y + 1)),
                ];

                for (nx, ny) in neighbors.into_iter().flatten() {
                    let nidx = (ny as usize) * wu + (nx as usize);
                    if !is_bg[nidx] && !visited[nidx] {
                        visited[nidx] = true;
                        queue.push_back((nx, ny));
                    }
                }
            }

            fg_total += comp.len();
            components.push((comp, has_protected));
        }
    }

    if components.len() <= 1 || fg_total == 0 {
        return;
    }

    let largest_idx = components
        .iter()
        .enumerate()
        .max_by_key(|(_, (comp, _))| comp.len())
        .map_or(0, |(i, _)| i);
    let min_area = ((fg_total as f64) * 0.005).ceil().max(1.0) as usize;

    for (i, (comp, has_protected)) in components.iter().enumerate() {
        if i != largest_idx && !has_protected && comp.len() < min_area {
            for &idx in comp {
                is_bg[idx] = true;
            }
        }
    }
}

fn apply_auto_background_cutout(
    rgba: &mut RgbaImage,
    bg_tolerance: u8,
    refinement_points: &[StickerRefinementPoint],
) {
    let (w, h) = rgba.dimensions();
    if w < 3 || h < 3 {
        return;
    }
    if refinement_points.is_empty() && rgba_has_transparent_border(rgba) {
        return;
    }

    let orig_raw = rgba.as_raw().clone();
    let border_coords = collect_border_coords(w, h);
    let tol_lab = 5.0 + f32::from(bg_tolerance) * 0.72;
    let step_tol = (tol_lab * 0.65).max(10.0);

    let labs: Vec<[f32; 3]> = orig_raw
        .as_chunks::<4>()
        .0
        .iter()
        .map(|p| rgb_to_lab([p[0], p[1], p[2]]))
        .collect();
    let edges = compute_color_gradient_map(rgba);

    let wu = w as usize;
    let total_px = wu * (h as usize);
    let mut protected_fg = vec![false; total_px];
    let mut palette = extract_border_lab_palette(rgba);
    let mut erase_seeds = Vec::new();

    for pt in refinement_points {
        let seed_xy = map_seed_point(w, h, pt.x, pt.y);
        let sidx = (seed_xy.1 as usize) * wu + (seed_xy.0 as usize);
        match pt.kind {
            StickerRefinementKind::EraseBackground => {
                erase_seeds.push(seed_xy);
                let seed_lab = labs[sidx];
                if min_palette_lab_dist(seed_lab, &palette) > 4.0 {
                    palette.push(seed_lab);
                }
            }
            StickerRefinementKind::KeepForeground => {
                let keep_tol = 6.0 + f32::from(bg_tolerance) * 0.75;
                let matched = collect_lab_connected_region(
                    rgba,
                    &labs,
                    &edges,
                    seed_xy,
                    keep_tol,
                    65,
                    |_| true,
                );
                for idx in matched {
                    protected_fg[idx] = true;
                }
            }
        }
    }

    if palette.is_empty() {
        return;
    }

    let ctx = BgCutoutCtx {
        rgba,
        labs: &labs,
        edges: &edges,
        border_coords: &border_coords,
        palette: &palette,
        protected_fg: &protected_fg,
    };
    let (mut is_bg, mut bg_count) = flood_fill_background(&ctx, tol_lab, step_tol, &erase_seeds);
    let mut active_tol = tol_lab;

    if bg_count * 100 > total_px * 96 {
        active_tol = tol_lab * 0.5;
        let retry = flood_fill_background(&ctx, active_tol, step_tol * 0.5, &erase_seeds);
        is_bg = retry.0;
        bg_count = retry.1;
        if bg_count * 100 > total_px * 96 {
            apply_rounded_square_mask(rgba);
            return;
        }
    }

    remove_small_foreground_islands_preserving(&mut is_bg, &protected_fg, w, h);

    let wi = w as isize;
    let hi = h as isize;
    let mut alpha_f = vec![0.0_f32; total_px];
    for y in 0..h {
        for x in 0..w {
            let idx = (y as usize) * wu + (x as usize);
            if is_bg[idx] {
                continue;
            }
            let src_a = orig_raw[idx * 4 + 3];
            if src_a == 0 {
                continue;
            }
            let mut a = f32::from(src_a) / 255.0;

            if !protected_fg[idx] {
                let mut min_bg_dist = f32::INFINITY;
                for dy in -1isize..=1 {
                    for dx in -1isize..=1 {
                        if dx == 0 && dy == 0 {
                            continue;
                        }
                        let nx = x as isize + dx;
                        let ny = y as isize + dy;
                        if nx < 0 || ny < 0 || nx >= wi || ny >= hi {
                            continue;
                        }
                        let nidx = (ny as usize) * wu + (nx as usize);
                        if is_bg[nidx] {
                            let d = if dx == 0 || dy == 0 {
                                1.0
                            } else {
                                std::f32::consts::SQRT_2
                            };
                            if d < min_bg_dist {
                                min_bg_dist = d;
                            }
                        }
                    }
                }

                if min_bg_dist <= 1.5 {
                    let color_dist = min_palette_lab_dist(labs[idx], &palette);
                    let sim = (1.0 - (color_dist - active_tol * 0.7) / (active_tol * 1.5).max(1.0))
                        .clamp(0.0, 1.0);
                    let dist_w = ((1.6 - min_bg_dist) / 0.8).clamp(0.0, 1.0);
                    a *= 1.0 - sim * dist_w * 0.85;
                }
            }
            alpha_f[idx] = a.clamp(0.0, 1.0);
        }
    }

    guided_filter_rgb_edge_band(rgba, &mut alpha_f);

    for (idx, px) in rgba.as_mut().as_chunks_mut::<4>().0.iter_mut().enumerate() {
        let a = if is_bg[idx] && !protected_fg[idx] {
            0.0
        } else if protected_fg[idx] {
            alpha_f[idx].max(1.0)
        } else {
            alpha_f[idx]
        };
        let alpha_u8 = (a * 255.0).round().clamp(0.0, 255.0) as u8;
        px[3] = px[3].min(alpha_u8);
    }

    decontaminate_foreground_edges_with_source(rgba, Some(&orig_raw), 235, 16);
}

fn apply_rounded_square_mask(rgba: &mut RgbaImage) {
    let (w, h) = rgba.dimensions();
    if w == 0 || h == 0 {
        return;
    }
    let wf = w as f32;
    let hf = h as f32;
    let cx = wf * 0.5;
    let cy = hf * 0.5;
    let hx = (wf * 0.5 - 0.5).max(0.5);
    let hy = (hf * 0.5 - 0.5).max(0.5);
    let r = (0.22 * wf.min(hf)).min(hx).min(hy);
    let bx = (hx - r).max(0.0);
    let by = (hy - r).max(0.0);

    for y in 0..h {
        let py = y as f32 + 0.5;
        let qy = (py - cy).abs() - by;
        for x in 0..w {
            let px = x as f32 + 0.5;
            let qx = (px - cx).abs() - bx;
            let sd = qx.max(0.0).hypot(qy.max(0.0)) + qx.max(qy).min(0.0) - r;
            let cov = ((0.75 - sd) / 1.5).clamp(0.0, 1.0);
            let p = rgba.get_pixel_mut(x, y);
            p.0[3] = (f32::from(p.0[3]) * cov).round().clamp(0.0, 255.0) as u8;
        }
    }
}

fn apply_circle_crop_and_mask(rgba: &RgbaImage) -> RgbaImage {
    let (w, h) = rgba.dimensions();
    let side = w.min(h);
    if side == 0 {
        return rgba.clone();
    }
    let ox = (w - side) / 2;
    let oy = (h - side) / 2;
    let mut out = image::imageops::crop_imm(rgba, ox, oy, side, side).to_image();
    let c = side as f32 * 0.5;
    let r = (c - 0.5).max(0.5);

    for y in 0..side {
        let dy = (y as f32 + 0.5) - c;
        for x in 0..side {
            let dx = (x as f32 + 0.5) - c;
            let sd = dx.hypot(dy) - r;
            let cov = ((0.75 - sd) / 1.5).clamp(0.0, 1.0);
            let p = out.get_pixel_mut(x, y);
            p.0[3] = (f32::from(p.0[3]) * cov).round().clamp(0.0, 255.0) as u8;
        }
    }
    out
}

fn trim_transparent_bbox_with_rect(rgba: &RgbaImage) -> (RgbaImage, (u32, u32, u32, u32)) {
    let (w, h) = rgba.dimensions();
    if w == 0 || h == 0 {
        return (rgba.clone(), (0, 0, 0, 0));
    }

    let mut min_x = w;
    let mut min_y = h;
    let mut max_x = 0u32;
    let mut max_y = 0u32;

    for y in 0..h {
        for x in 0..w {
            if rgba.get_pixel(x, y).0[3] >= ALPHA_TRIM_THRESHOLD {
                min_x = min_x.min(x);
                min_y = min_y.min(y);
                max_x = max_x.max(x);
                max_y = max_y.max(y);
            }
        }
    }

    if min_x > max_x || min_y > max_y {
        return (rgba.clone(), (0, 0, w, h));
    }

    let x0 = min_x.saturating_sub(1);
    let y0 = min_y.saturating_sub(1);
    let x1 = (max_x + 1).min(w - 1);
    let y1 = (max_y + 1).min(h - 1);
    let crop_w = x1 - x0 + 1;
    let crop_h = y1 - y0 + 1;
    (
        image::imageops::crop_imm(rgba, x0, y0, crop_w, crop_h).to_image(),
        (x0, y0, crop_w, crop_h),
    )
}

/// Exact separable $O(W \cdot H)$ 2D Squared Euclidean Distance Transform (Felzenszwalb & Huttenlocher).
#[cfg(any(windows, test))]
fn squared_edt_2d(mask: &[bool], w: usize, h: usize) -> Vec<f32> {
    if w == 0 || h == 0 || mask.len() != w * h {
        return vec![EDT_INF; w.saturating_mul(h)];
    }

    let max_n = w.max(h);
    let mut col_dt = vec![EDT_INF; w * h];
    let mut out = vec![EDT_INF; w * h];
    let mut col_in = vec![EDT_INF; h];
    let mut col_out = vec![EDT_INF; h];
    let mut v = vec![0usize; max_n];
    let mut z = vec![0.0f32; max_n + 1];

    for x in 0..w {
        for (y, slot) in col_in.iter_mut().enumerate() {
            *slot = if mask[y * w + x] { 0.0 } else { EDT_INF };
        }
        edt_1d(&col_in, &mut col_out, &mut v, &mut z);
        for (y, &val) in col_out.iter().enumerate() {
            col_dt[y * w + x] = val;
        }
    }

    for (row_slice, out_row) in col_dt.chunks_exact(w).zip(out.chunks_exact_mut(w)) {
        edt_1d(row_slice, out_row, &mut v, &mut z);
    }

    out
}

#[cfg(any(windows, test))]
fn edt_1d(f: &[f32], out: &mut [f32], v: &mut [usize], z: &mut [f32]) {
    let n = f.len();
    if n == 0 {
        return;
    }

    let Some(first_q) = f.iter().position(|&val| val < EDT_INF) else {
        out.fill(EDT_INF);
        return;
    };

    v[0] = first_q;
    z[0] = f32::NEG_INFINITY;
    z[1] = f32::INFINITY;
    let mut k = 0usize;

    for (q, &fq_base) in f.iter().enumerate().skip(first_q + 1) {
        if fq_base >= EDT_INF {
            continue;
        }
        let fq = fq_base + (q as f32) * (q as f32);
        let s = loop {
            let r = v[k];
            let fr = f[r] + (r as f32) * (r as f32);
            let cand = (fq - fr) / (2.0 * ((q - r) as f32));
            if cand <= z[k] && k > 0 {
                k -= 1;
            } else {
                break cand;
            }
        };
        k += 1;
        v[k] = q;
        z[k] = s;
        z[k + 1] = f32::INFINITY;
    }

    let mut env_idx = 0usize;
    for (q, dst) in out.iter_mut().enumerate() {
        let qf = q as f32;
        while z[env_idx + 1] < qf {
            env_idx += 1;
        }
        let r = v[env_idx];
        let d = qf - r as f32;
        *dst = d * d + f[r];
    }
}

#[cfg(windows)]
fn render_caption_bitmap(caption: &str, target_max: u32, scale: f32) -> Option<CaptionBitmap> {
    if caption.is_empty() {
        return None;
    }

    let text_margin_x = (8.0 * scale).ceil().max(2.0) as u32;
    let max_box_w = target_max.saturating_sub(text_margin_x * 2).max(24);
    let stroke_r = (3.5 * scale).max(1.0);
    let stroke_pad = stroke_r.ceil() as u32 + 1;
    let raster_max_w = max_box_w.saturating_sub(stroke_pad * 2).max(20);
    let max_box_h = (target_max / 3).max(24);

    let mut font_px = (44.0 * scale).clamp(10.0, 96.0);
    let mut chosen: Option<(u32, u32, Vec<u8>)> = None;

    for _ in 0..6 {
        let candidate = crate::platform::media_win::rasterize_bold_text_rgba(
            caption,
            font_px,
            [255, 255, 255, 255],
            raster_max_w,
        );
        if let Some((tw, th, px)) = candidate {
            let line_cap = ((font_px * 2.8).ceil() as u32).min(max_box_h);
            let fits = tw + stroke_pad * 2 <= max_box_w && th <= line_cap;
            chosen = Some((tw, th, px));
            if fits || font_px <= 11.0 {
                break;
            }
        } else if font_px <= 11.0 {
            break;
        }
        font_px = (font_px * 0.80).max(10.0);
    }

    let (tw, th, text_rgba) = chosen?;
    let pw = tw + stroke_pad * 2;
    let ph = th + stroke_pad * 2;
    let pwu = pw as usize;
    let phu = ph as usize;

    let mut mask = vec![false; pwu * phu];
    let mut has_any = false;
    for y in 0..th {
        for x in 0..tw {
            let src_a = text_rgba[((y as usize) * (tw as usize) + (x as usize)) * 4 + 3];
            if src_a >= 48 {
                let my = (y + stroke_pad) as usize;
                let mx = (x + stroke_pad) as usize;
                mask[my * pwu + mx] = true;
                has_any = true;
            }
        }
    }
    if !has_any {
        return None;
    }

    let dist_sq = squared_edt_2d(&mask, pwu, phu);
    let mut out_rgba = vec![0u8; pwu * phu * 4];
    for y in 0..ph {
        for x in 0..pw {
            let idx = (y as usize) * pwu + (x as usize);
            let d = dist_sq[idx].sqrt();
            let stroke_cov = ((stroke_r + 0.6 - d) / 1.2).clamp(0.0, 1.0);
            let stroke_a = (stroke_cov * 235.0).round().clamp(0.0, 235.0) as u8;
            let mut px = [16, 16, 20, stroke_a];

            if x >= stroke_pad
                && x < stroke_pad + tw
                && y >= stroke_pad
                && y < stroke_pad + th
            {
                let sx = (x - stroke_pad) as usize;
                let sy = (y - stroke_pad) as usize;
                let sidx = (sy * (tw as usize) + sx) * 4;
                let fg = [
                    text_rgba[sidx],
                    text_rgba[sidx + 1],
                    text_rgba[sidx + 2],
                    text_rgba[sidx + 3],
                ];
                px = blend_pixel_over(fg, px);
            }

            let oidx = idx * 4;
            out_rgba[oidx..oidx + 4].copy_from_slice(&px);
        }
    }

    let img = RgbaImage::from_raw(pw, ph, out_rgba)?;
    let (trimmed, _) = trim_transparent_bbox_with_rect(&img);
    let (cw, ch) = trimmed.dimensions();
    if cw > max_box_w || ch > max_box_h {
        let (fw, fh) = fit_dimensions_preserving_aspect(cw, ch, max_box_w, max_box_h);
        let resized = image::imageops::resize(&trimmed, fw, fh, FilterType::Lanczos3);
        Some(CaptionBitmap {
            w: resized.width(),
            h: resized.height(),
            rgba: resized.into_raw(),
        })
    } else {
        Some(CaptionBitmap {
            w: cw,
            h: ch,
            rgba: trimmed.into_raw(),
        })
    }
}

#[cfg(not(windows))]
fn render_caption_bitmap(_caption: &str, _target_max: u32, _scale: f32) -> Option<CaptionBitmap> {
    None
}

fn blit_rgba(
    src: &RgbaImage,
    dst: &mut [u8],
    dst_w: u32,
    dst_h: u32,
    offset_x: u32,
    offset_y: u32,
) {
    let (sw, sh) = src.dimensions();
    let src_raw = src.as_raw();
    for y in 0..sh {
        let dy = offset_y + y;
        if dy >= dst_h {
            break;
        }
        for x in 0..sw {
            let dx = offset_x + x;
            if dx >= dst_w {
                break;
            }
            let sidx = ((y as usize) * (sw as usize) + (x as usize)) * 4;
            let didx = ((dy as usize) * (dst_w as usize) + (dx as usize)) * 4;
            dst[didx..didx + 4].copy_from_slice(&src_raw[sidx..sidx + 4]);
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn composite_rgba_over(
    src: &[u8],
    src_w: u32,
    src_h: u32,
    dst: &mut [u8],
    dst_w: u32,
    dst_h: u32,
    offset_x: u32,
    offset_y: u32,
) {
    for y in 0..src_h {
        let dy = offset_y + y;
        if dy >= dst_h {
            break;
        }
        for x in 0..src_w {
            let dx = offset_x + x;
            if dx >= dst_w {
                break;
            }
            let sidx = ((y as usize) * (src_w as usize) + (x as usize)) * 4;
            let didx = ((dy as usize) * (dst_w as usize) + (dx as usize)) * 4;
            let fg = [src[sidx], src[sidx + 1], src[sidx + 2], src[sidx + 3]];
            let bg = [dst[didx], dst[didx + 1], dst[didx + 2], dst[didx + 3]];
            let blended = blend_pixel_over(fg, bg);
            dst[didx..didx + 4].copy_from_slice(&blended);
        }
    }
}

/// Straight-alpha Porter-Duff `source-over` (`src` over `dst`).
#[inline]
fn blend_pixel_over(src: [u8; 4], dst: [u8; 4]) -> [u8; 4] {
    if src[3] == 255 {
        return src;
    }
    if src[3] == 0 {
        return dst;
    }
    if dst[3] == 0 {
        return src;
    }

    let sa = f32::from(src[3]) / 255.0;
    let da = f32::from(dst[3]) / 255.0;
    let inv_sa = 1.0 - sa;
    let out_a = sa + da * inv_sa;
    if out_a <= 1e-6 {
        return [0, 0, 0, 0];
    }

    let blend_ch = |sc: u8, dc: u8| -> u8 {
        let num = f32::from(sc) * sa + f32::from(dc) * da * inv_sa;
        (num / out_a).round().clamp(0.0, 255.0) as u8
    };

    [
        blend_ch(src[0], dst[0]),
        blend_ch(src[1], dst[1]),
        blend_ch(src[2], dst[2]),
        (out_a * 255.0).round().clamp(0.0, 255.0) as u8,
    ]
}

#[cfg(test)]
mod tests {
    use super::*;
    use image::ImageFormat;
    use std::path::PathBuf;

    struct TempDirGuard(PathBuf);
    impl Drop for TempDirGuard {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    fn make_temp_dir(prefix: &str) -> TempDirGuard {
        let seq = ATOMIC_TMP_SEQ.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!("{prefix}_{}_{seq}", std::process::id()));
        std::fs::create_dir_all(&dir).expect("create temp sticker test dir");
        TempDirGuard(dir)
    }

    fn pixel_at(buf: &[u8], w: u32, x: u32, y: u32) -> [u8; 4] {
        let idx = ((y as usize) * (w as usize) + (x as usize)) * 4;
        [buf[idx], buf[idx + 1], buf[idx + 2], buf[idx + 3]]
    }

    #[test]
    fn auto_background_removes_solid_white_and_preserves_subject() {
        let mut rgba = RgbaImage::from_pixel(128, 128, image::Rgba([255, 255, 255, 255]));
        for y in 36..92u32 {
            for x in 36..92u32 {
                rgba.put_pixel(x, y, image::Rgba([220, 40, 40, 255]));
            }
        }
        let dyn_img = DynamicImage::ImageRgba8(rgba);
        let opts = StickerBuildOptions {
            cutout_mode: StickerCutoutMode::AutoBackground,
            padding_px: 8,
            ..Default::default()
        };
        let (w, h, out) = build_sticker_rgba_from_image(&dyn_img, &opts, STICKER_MAX_DIM)
            .expect("auto background removal succeeds");

        assert!(w <= STICKER_MAX_DIM && h <= STICKER_MAX_DIM);
        assert_eq!(pixel_at(&out, w, 0, 0)[3], 0);
        assert_eq!(pixel_at(&out, w, w - 1, 0)[3], 0);
        assert_eq!(pixel_at(&out, w, 0, h - 1)[3], 0);
        assert_eq!(pixel_at(&out, w, w - 1, h - 1)[3], 0);

        let center = pixel_at(&out, w, w / 2, h / 2);
        assert_eq!(center, [220, 40, 40, 255]);
    }

    #[test]
    fn auto_background_preserves_existing_transparency() {
        let mut rgba = RgbaImage::from_pixel(128, 128, image::Rgba([0, 0, 0, 0]));
        for y in 36..92u32 {
            for x in 36..92u32 {
                rgba.put_pixel(x, y, image::Rgba([252, 252, 252, 255]));
            }
        }
        let dyn_img = DynamicImage::ImageRgba8(rgba);
        let opts = StickerBuildOptions {
            cutout_mode: StickerCutoutMode::AutoBackground,
            padding_px: 8,
            ..Default::default()
        };
        let (w, h, out) = build_sticker_rgba_from_image(&dyn_img, &opts, STICKER_MAX_DIM)
            .expect("existing transparency must be preserved");

        assert_eq!(pixel_at(&out, w, 0, 0)[3], 0);
        assert_eq!(pixel_at(&out, w, w - 1, h - 1)[3], 0);
        let center = pixel_at(&out, w, w / 2, h / 2);
        assert_eq!(center, [252, 252, 252, 255]);
    }

    #[test]
    fn auto_background_removes_tiny_corner_noise_island_while_keeping_secondary_subject() {
        let mut img = RgbaImage::from_pixel(128, 128, image::Rgba([0, 0, 0, 255]));
        for y in 30..100u32 {
            for x in 30..100u32 {
                img.put_pixel(x, y, image::Rgba([255, 255, 255, 255]));
            }
        }
        for y in 4..7u32 {
            for x in 4..7u32 {
                img.put_pixel(x, y, image::Rgba([255, 255, 255, 255]));
            }
        }
        for y in 16..28u32 {
            for x in 106..118u32 {
                img.put_pixel(x, y, image::Rgba([255, 255, 255, 255]));
            }
        }

        apply_auto_background_cutout(&mut img, 28, &[]);

        assert_eq!(img.get_pixel(0, 0).0[3], 0);
        assert_eq!(img.get_pixel(5, 5).0[3], 0);
        for y in 4..7u32 {
            for x in 4..7u32 {
                assert_eq!(img.get_pixel(x, y).0[3], 0);
            }
        }
        assert_eq!(img.get_pixel(65, 65).0[3], 255);
        assert_eq!(img.get_pixel(112, 22).0[3], 255);
    }

    #[test]
    fn cutout_produces_no_white_border_around_subject() {
        let mut rgba = RgbaImage::from_pixel(120, 120, image::Rgba([0, 0, 0, 0]));
        for y in 30..90u32 {
            for x in 30..90u32 {
                rgba.put_pixel(x, y, image::Rgba([30, 120, 230, 255]));
            }
        }
        let dyn_img = DynamicImage::ImageRgba8(rgba);
        let opts = StickerBuildOptions {
            cutout_mode: StickerCutoutMode::KeepOriginal,
            padding_px: 10,
            ..Default::default()
        };
        let (w, h, out) = build_sticker_rgba_from_image(&dyn_img, &opts, STICKER_MAX_DIM)
            .expect("sticker cutout succeeds");

        assert_eq!(pixel_at(&out, w, 0, 0)[3], 0);
        assert_eq!(pixel_at(&out, w, w - 1, 0)[3], 0);
        assert_eq!(pixel_at(&out, w, 0, h - 1)[3], 0);
        assert_eq!(pixel_at(&out, w, w - 1, h - 1)[3], 0);

        let center = pixel_at(&out, w, w / 2, h / 2);
        assert_eq!(center, [30, 120, 230, 255]);

        assert!(
            out.as_chunks::<4>()
                .0
                .iter()
                .all(|p| !(p[0] > 240 && p[1] > 240 && p[2] > 240 && p[3] > 0)),
            "unexpected opaque white border pixel in cutout output"
        );
    }

    #[test]
    fn circle_and_rounded_square_cutouts_mask_corners() {
        let rgba = RgbaImage::from_pixel(160, 100, image::Rgba([45, 190, 110, 255]));
        let dyn_img = DynamicImage::ImageRgba8(rgba);

        let circle_opts = StickerBuildOptions {
            cutout_mode: StickerCutoutMode::Circle,
            padding_px: 0,
            ..Default::default()
        };
        let (cw, ch, c_out) =
            build_sticker_rgba_from_image(&dyn_img, &circle_opts, STICKER_MAX_DIM)
                .expect("circle cutout succeeds");
        assert_eq!(cw, ch);
        assert_eq!(pixel_at(&c_out, cw, 0, 0)[3], 0);
        assert_eq!(pixel_at(&c_out, cw, cw - 1, 0)[3], 0);
        assert_eq!(pixel_at(&c_out, cw, 0, ch - 1)[3], 0);
        assert_eq!(pixel_at(&c_out, cw, cw - 1, ch - 1)[3], 0);
        assert_eq!(pixel_at(&c_out, cw, cw / 2, ch / 2), [45, 190, 110, 255]);

        let rsq_opts = StickerBuildOptions {
            cutout_mode: StickerCutoutMode::RoundedSquare,
            padding_px: 0,
            ..Default::default()
        };
        let (rw, rh, r_out) =
            build_sticker_rgba_from_image(&dyn_img, &rsq_opts, STICKER_MAX_DIM)
                .expect("rounded square cutout succeeds");
        assert!(rw > rh);
        assert_eq!(pixel_at(&r_out, rw, 0, 0)[3], 0);
        assert_eq!(pixel_at(&r_out, rw, rw - 1, 0)[3], 0);
        assert_eq!(pixel_at(&r_out, rw, 0, rh - 1)[3], 0);
        assert_eq!(pixel_at(&r_out, rw, rw - 1, rh - 1)[3], 0);
        assert_eq!(pixel_at(&r_out, rw, rw / 2, rh / 2), [45, 190, 110, 255]);
    }

    #[test]
    fn encode_rgba_to_webp_roundtrips_with_alpha() {
        let mut rgba = vec![0u8; 8 * 6 * 4];
        for y in 0..6u32 {
            for x in 0..8u32 {
                let idx = ((y * 8 + x) * 4) as usize;
                rgba[idx] = (x * 30) as u8;
                rgba[idx + 1] = (y * 40) as u8;
                rgba[idx + 2] = 175;
                rgba[idx + 3] = if (x + y).is_multiple_of(2) { 0 } else { 210 };
            }
        }

        let webp_bytes = encode_rgba_to_webp(&rgba, 8, 6).expect("WebP encoding succeeds");
        assert!(webp_bytes.starts_with(b"RIFF"));
        assert_eq!(&webp_bytes[8..12], b"WEBP");

        let decoded = image::load_from_memory_with_format(&webp_bytes, ImageFormat::WebP)
            .expect("WebP roundtrip decodes cleanly")
            .to_rgba8();
        assert_eq!(decoded.dimensions(), (8, 6));
        assert_eq!(decoded.as_raw(), &rgba);

        assert!(encode_rgba_to_webp(&[], 0, 6).is_err());
        assert!(encode_rgba_to_webp(&[0u8; 12], 2, 2).is_err());
    }

    #[test]
    fn squared_edt_2d_matches_exact_euclidean_distances() {
        let mut mask = vec![false; 5 * 5];
        mask[2 * 5 + 2] = true;
        let dt = squared_edt_2d(&mask, 5, 5);
        assert_eq!(dt[2 * 5 + 2], 0.0);
        assert_eq!(dt[0], 8.0);
        assert_eq!(dt[2 * 5 + 4], 4.0);
        assert_eq!(dt[5 + 3], 2.0);

        let empty_dt = squared_edt_2d(&[false; 9], 3, 3);
        assert!(empty_dt.iter().all(|&v| v >= EDT_INF));
    }

    #[test]
    fn build_sticker_respects_preview_bounds_and_writes_webp_file() {
        let img = DynamicImage::ImageRgba8(RgbaImage::from_pixel(
            1200,
            600,
            image::Rgba([20, 140, 220, 255]),
        ));
        let opts = StickerBuildOptions {
            cutout_mode: StickerCutoutMode::RoundedSquare,
            ..Default::default()
        };
        let (pw, ph, preview) =
            build_sticker_rgba_from_image(&img, &opts, STICKER_PREVIEW_MAX_DIM)
                .expect("preview build succeeds");
        assert!(pw <= STICKER_PREVIEW_MAX_DIM && ph <= STICKER_PREVIEW_MAX_DIM);
        assert!(pw > ph);
        assert_eq!(preview.len(), (pw as usize) * (ph as usize) * 4);

        let zero_img = DynamicImage::ImageRgba8(RgbaImage::new(0, 10));
        assert!(build_sticker_rgba_from_image(&zero_img, &opts, STICKER_MAX_DIM).is_err());
        assert!(build_sticker_rgba_from_image(&img, &opts, 0).is_err());

        let dir = make_temp_dir("zalorust_sticker_maker");
        let src_path = dir.0.join("src.png");
        let out_path = dir.0.join("nested").join("sticker.webp");
        img.save(&src_path).expect("save source png");

        let (fw, fh) =
            build_custom_sticker_file(&src_path, &out_path, &opts).expect("build file succeeds");
        assert!(fw <= STICKER_MAX_DIM && fh <= STICKER_MAX_DIM);
        let written = std::fs::read(&out_path).expect("read output webp");
        assert!(written.starts_with(b"RIFF"));
        assert!(!is_animated_webp_file(&out_path));
        assert!(!is_animated_webp_file(&dir.0.join("missing.webp")));
        assert!(build_custom_sticker_file(&dir.0.join("missing.png"), &out_path, &opts).is_err());
    }

    #[test]
    fn animated_webp_detection_and_passthrough_preserves_bytes() {
        fn make_chunk(fourcc: &[u8; 4], payload: &[u8]) -> Vec<u8> {
            let mut out = Vec::with_capacity(8 + payload.len() + 1);
            out.extend_from_slice(fourcc);
            out.extend_from_slice(&(payload.len() as u32).to_le_bytes());
            out.extend_from_slice(payload);
            if !payload.len().is_multiple_of(2) {
                out.push(0);
            }
            out
        }

        let frame1 = encode_rgba_to_webp(&[255, 0, 0, 255].repeat(64), 8, 8).expect("frame1");
        let frame2 = encode_rgba_to_webp(&[0, 255, 0, 255].repeat(64), 8, 8).expect("frame2");

        let vp8x = make_chunk(
            b"VP8X",
            &[0x12, 0, 0, 0, 7, 0, 0, 7, 0, 0], // alpha + animation, 8x8
        );
        let anim = make_chunk(b"ANIM", &[0, 0, 0, 0, 0, 0]);

        let build_anmf = |webp: &[u8]| -> Vec<u8> {
            let mut payload = vec![
                0, 0, 0, // x / 2
                0, 0, 0, // y / 2
                7, 0, 0, // w - 1
                7, 0, 0, // h - 1
                100, 0, 0, // duration 100ms
                0, // flags
            ];
            payload.extend_from_slice(&webp[12..]);
            make_chunk(b"ANMF", &payload)
        };

        let mut body = Vec::new();
        body.extend_from_slice(b"WEBP");
        body.extend_from_slice(&vp8x);
        body.extend_from_slice(&anim);
        body.extend_from_slice(&build_anmf(&frame1));
        body.extend_from_slice(&build_anmf(&frame2));

        let mut animated_webp = Vec::with_capacity(8 + body.len());
        animated_webp.extend_from_slice(b"RIFF");
        animated_webp.extend_from_slice(&(body.len() as u32).to_le_bytes());
        animated_webp.extend_from_slice(&body);

        let dir = make_temp_dir("zalorust_anim_webp");
        let src_path = dir.0.join("anim.webp");
        let out_passthrough = dir.0.join("out_pass.webp");
        let out_styled = dir.0.join("out_styled.webp");
        std::fs::write(&src_path, &animated_webp).expect("write animated webp");

        assert!(is_animated_webp_file(&src_path));

        let pass_opts = StickerBuildOptions {
            cutout_mode: StickerCutoutMode::KeepOriginal,
            padding_px: 0,
            caption_text: String::new(),
            ..Default::default()
        };
        let (pw, ph) = build_custom_sticker_file(&src_path, &out_passthrough, &pass_opts)
            .expect("animated passthrough succeeds");
        assert_eq!((pw, ph), (8, 8));
        assert_eq!(
            std::fs::read(&out_passthrough).expect("read passthrough"),
            animated_webp
        );

        let styled_opts = StickerBuildOptions {
            cutout_mode: StickerCutoutMode::RoundedSquare,
            padding_px: 10,
            ..Default::default()
        };
        let (sw, sh) = build_custom_sticker_file(&src_path, &out_styled, &styled_opts)
            .expect("styled export succeeds");
        assert!(sw > 0 && sh > 0);
        assert!(!is_animated_webp_file(&out_styled));
    }

    #[cfg(windows)]
    #[test]
    fn caption_overlay_renders_into_sticker_without_exceeding_max_dim() {
        let img = DynamicImage::ImageRgba8(RgbaImage::from_pixel(
            400,
            400,
            image::Rgba([70, 150, 230, 255]),
        ));
        for pos in [StickerTextPosition::Bottom, StickerTextPosition::Top] {
            let opts = StickerBuildOptions {
                cutout_mode: StickerCutoutMode::RoundedSquare,
                caption_text: "Chào bạn!".to_string(),
                caption_pos: pos,
                ..Default::default()
            };
            let (w, h, rgba) = build_sticker_rgba_from_image(&img, &opts, STICKER_MAX_DIM)
                .expect("caption overlay succeeds");
            assert!(w <= STICKER_MAX_DIM && h <= STICKER_MAX_DIM);
            assert!(
                rgba.as_chunks::<4>()
                    .0
                    .iter()
                    .any(|p| p[3] > 200 && p[0] > 240 && p[1] > 240 && p[2] > 240),
                "expected white caption/outline pixels for {pos:?}"
            );
            assert!(
                rgba.as_chunks::<4>()
                    .0
                    .iter()
                    .any(|p| p[3] > 180 && p[0] < 40 && p[1] < 40 && p[2] < 40),
                "expected dark caption stroke pixels for {pos:?}"
            );
        }
    }

    #[test]
    fn rgb_to_lab_and_decontaminate_removes_bright_halo_on_dark_edge() {
        let black = rgb_to_lab([0, 0, 0]);
        assert!(black[0].abs() < 0.05 && black[1].abs() < 0.05 && black[2].abs() < 0.05);

        let white = rgb_to_lab([255, 255, 255]);
        assert!((white[0] - 100.0).abs() < 0.05 && white[1].abs() < 0.05 && white[2].abs() < 0.05);

        let red = rgb_to_lab([220, 40, 40]);
        let d_rw = lab_distance(red, white);
        let d_wr = lab_distance(white, red);
        assert!(d_rw > 70.0);
        assert!((d_rw - d_wr).abs() < 1e-4);

        let mut img = RgbaImage::from_pixel(32, 32, image::Rgba([0, 0, 0, 0]));
        for y in 9..23u32 {
            for x in 9..23u32 {
                let is_ring = x == 9 || x == 22 || y == 9 || y == 22;
                let px = if is_ring {
                    [245, 245, 245, 90]
                } else {
                    [18, 22, 30, 255]
                };
                img.put_pixel(x, y, image::Rgba(px));
            }
        }

        decontaminate_foreground_edges(&mut img, 235);

        assert_eq!(img.get_pixel(16, 16).0, [18, 22, 30, 255]);
        assert_eq!(img.get_pixel(0, 0).0, [0, 0, 0, 0]);

        let halo = img.get_pixel(9, 16).0;
        assert_eq!(halo[3], 90);
        assert!(
            halo[0] < 150 && halo[1] < 150 && halo[2] < 150,
            "expected bright edge halo to be decontaminated toward dark interior, got {halo:?}"
        );
    }

    #[test]
    fn apply_ai_matte_respects_tolerance_and_refinement_points() {
        let mut base = RgbaImage::from_pixel(64, 64, image::Rgba([200, 200, 200, 255]));
        let mut matte_alpha = vec![0.05_f32; 64 * 64];

        for y in 10..54u32 {
            for x in 10..54u32 {
                let idx = (y as usize) * 64 + (x as usize);
                if (14..50).contains(&x) && (14..50).contains(&y) {
                    matte_alpha[idx] = 0.96;
                    if (24..40).contains(&x) && (24..40).contains(&y) {
                        base.put_pixel(x, y, image::Rgba([240, 245, 250, 255]));
                    } else {
                        base.put_pixel(x, y, image::Rgba([220, 40, 40, 255]));
                    }
                } else {
                    base.put_pixel(x, y, image::Rgba([210, 170, 170, 255]));
                    matte_alpha[idx] = 0.36;
                }
            }
        }

        let matte = CachedAiMatte {
            width: 64,
            height: 64,
            alpha: matte_alpha,
            logits: None,
        };

        let mut low_tol = base.clone();
        apply_ai_matte_to_rgba(&mut low_tol, &matte, 0, &[]);
        assert_eq!(low_tol.get_pixel(0, 0).0, [0, 0, 0, 0]);
        assert!(low_tol.get_pixel(12, 32).0[3] > 80);
        assert!(low_tol.get_pixel(18, 32).0[3] > 230);

        let mut high_tol = base.clone();
        apply_ai_matte_to_rgba(&mut high_tol, &matte, 80, &[]);
        assert_eq!(high_tol.get_pixel(0, 0).0, [0, 0, 0, 0]);
        assert_eq!(high_tol.get_pixel(12, 32).0[3], 0);
        assert!(high_tol.get_pixel(18, 32).0[3] > 220);

        let erase_center = [StickerRefinementPoint {
            x: 0.5,
            y: 0.5,
            kind: StickerRefinementKind::EraseBackground,
        }];
        let mut hole_img = base.clone();
        apply_ai_matte_to_rgba(&mut hole_img, &matte, 28, &erase_center);
        assert_eq!(hole_img.get_pixel(0, 0).0[3], 0);
        assert_eq!(hole_img.get_pixel(32, 32).0[3], 0);
        assert_eq!(hole_img.get_pixel(26, 26).0[3], 0);
        assert_eq!(hole_img.get_pixel(18, 32).0[3], 255);

        let dyn_img = DynamicImage::ImageRgba8(base);
        let opts = StickerBuildOptions {
            cutout_mode: StickerCutoutMode::AutoBackground,
            bg_tolerance: 28,
            padding_px: 4,
            refinement_points: erase_center.to_vec(),
            ..Default::default()
        };
        let out = build_sticker_rgba_with_matte(&dyn_img, &opts, STICKER_MAX_DIM, Some(&matte))
            .expect("ai matte render succeeds");
        assert_eq!(out.work_size, (64, 64));
        assert!(out.trim_bbox.2 < 64 && out.trim_bbox.3 < 64);
        assert_eq!(pixel_at(&out.rgba, out.width, 0, 0)[3], 0);
        assert_eq!(
            pixel_at(&out.rgba, out.width, out.width / 2, out.height / 2)[3],
            0
        );
        assert!(
            out.rgba
                .as_chunks::<4>()
                .0
                .iter()
                .any(|p| p[3] > 230 && p[0] > 180 && p[1] < 80 && p[2] < 80),
            "expected opaque red subject pixels in AI matte sticker output"
        );
    }

    #[test]
    fn logit_matte_and_keep_refinement_preserve_dark_hair_and_unmix_white_halo() {
        let mut dark_portrait = RgbaImage::from_pixel(64, 64, image::Rgba([0, 0, 0, 255]));
        let mut logits = vec![-12.0_f32; 64 * 64];
        for y in 12..52u32 {
            for x in 12..52u32 {
                let idx = (y as usize) * 64 + (x as usize);
                // Top-right dark hair matching dark background (RGB 4,4,4 vs 0,0,0)
                if x >= 32 && y < 28 {
                    dark_portrait.put_pixel(x, y, image::Rgba([4, 4, 5, 255]));
                } else {
                    dark_portrait.put_pixel(x, y, image::Rgba([180, 130, 110, 255]));
                }
                logits[idx] = 8.0;
            }
        }
        // Small detached dark accessory at (56..60, 30..34) where model had negative logit
        for y in 30..34u32 {
            for x in 56..60u32 {
                dark_portrait.put_pixel(x, y, image::Rgba([35, 90, 200, 255]));
            }
        }

        let matte = CachedAiMatte {
            width: 64,
            height: 64,
            alpha: logits.iter().map(|&z| sigmoid_clamped(z)).collect(),
            logits: Some(logits),
        };

        let keep_pt = [StickerRefinementPoint {
            x: 58.0 / 63.0,
            y: 32.0 / 63.0,
            kind: StickerRefinementKind::KeepForeground,
        }];
        let mut out = dark_portrait.clone();
        apply_ai_matte_to_rgba(&mut out, &matte, 28, &keep_pt);

        // Dark-on-dark hair stays opaque (not eroded by guided filter)
        assert_eq!(out.get_pixel(40, 18).0, [4, 4, 5, 255]);
        // User KeepForeground point restores detached accessory and survives island pruning
        assert_eq!(out.get_pixel(58, 32).0, [35, 90, 200, 255]);
        // Background stays fully zeroed RGBA
        assert_eq!(out.get_pixel(2, 2).0, [0, 0, 0, 0]);

        // Verify dual-sided unmixing removes white background halo from dark hair edge
        let mut white_bg = RgbaImage::from_pixel(32, 32, image::Rgba([250, 250, 250, 255]));
        for y in 8..24u32 {
            for x in 8..24u32 {
                let is_edge = x == 8 || x == 23 || y == 8 || y == 23;
                if is_edge {
                    // 50% mix of dark hair [20, 20, 20] and white bg [250, 250, 250] => [135, 135, 135]
                    white_bg.put_pixel(x, y, image::Rgba([135, 135, 135, 128]));
                } else {
                    white_bg.put_pixel(x, y, image::Rgba([20, 20, 20, 255]));
                }
            }
        }
        let orig_src = white_bg.as_raw().clone();
        for y in 0..32u32 {
            for x in 0..32u32 {
                if !(8..24).contains(&x) || !(8..24).contains(&y) {
                    white_bg.get_pixel_mut(x, y).0[3] = 0;
                }
            }
        }
        decontaminate_foreground_edges_with_source(&mut white_bg, Some(&orig_src), 240, 16);
        let unmixed = white_bg.get_pixel(8, 16).0;
        assert_eq!(unmixed[3], 128);
        assert!(
            unmixed[0] < 45 && unmixed[1] < 45 && unmixed[2] < 45,
            "expected dual-sided unmix to recover dark hair color < 45, got {unmixed:?}"
        );
    }

    #[test]
    fn lab_multicluster_fallback_removes_two_tone_background_and_respects_edge() {
        let mut two_tone = RgbaImage::new(128, 128);
        for y in 0..128u32 {
            for x in 0..128u32 {
                let px = if (36..92).contains(&x) && (36..92).contains(&y) {
                    [230, 120, 35, 255]
                } else if y < 64 {
                    [245, 240, 230, 255]
                } else {
                    [35, 55, 95, 255]
                };
                two_tone.put_pixel(x, y, image::Rgba(px));
            }
        }

        apply_auto_background_cutout(&mut two_tone, 28, &[]);

        assert_eq!(two_tone.get_pixel(0, 0).0[3], 0);
        assert_eq!(two_tone.get_pixel(127, 0).0[3], 0);
        assert_eq!(two_tone.get_pixel(0, 127).0[3], 0);
        assert_eq!(two_tone.get_pixel(127, 127).0[3], 0);
        assert_eq!(two_tone.get_pixel(20, 48).0[3], 0);
        assert_eq!(two_tone.get_pixel(20, 80).0[3], 0);
        assert_eq!(two_tone.get_pixel(64, 48).0, [230, 120, 35, 255]);
        assert_eq!(two_tone.get_pixel(64, 80).0, [230, 120, 35, 255]);

        let mut edge_img = RgbaImage::new(128, 128);
        for y in 0..128u32 {
            for x in 0..128u32 {
                if (40..88).contains(&x) && (40..88).contains(&y) {
                    edge_img.put_pixel(x, y, image::Rgba([180, 185, 190, 255]));
                } else {
                    let dx = if x < 40 { 40 - x } else { x.saturating_sub(87) };
                    let dy = if y < 40 { 40 - y } else { y.saturating_sub(87) };
                    let dist = dx.max(dy).min(20);
                    let v = (225 + (dist * 30) / 20) as u8;
                    edge_img.put_pixel(x, y, image::Rgba([v, v, v, 255]));
                }
            }
        }

        apply_auto_background_cutout(&mut edge_img, 35, &[]);

        assert_eq!(edge_img.get_pixel(0, 0).0[3], 0);
        assert_eq!(edge_img.get_pixel(30, 64).0[3], 0);
        assert_eq!(edge_img.get_pixel(64, 64).0, [180, 185, 190, 255]);
        assert_eq!(edge_img.get_pixel(44, 64).0[3], 255);

        // Verify isoluminant colored edge (red subject on isoluminant green background) + classical Keep/Erase
        let mut iso_img = RgbaImage::from_pixel(96, 96, image::Rgba([40, 150, 40, 255]));
        for y in 24..72u32 {
            for x in 24..72u32 {
                if (40..56).contains(&x) && (40..56).contains(&y) {
                    iso_img.put_pixel(x, y, image::Rgba([40, 150, 40, 255]));
                } else {
                    iso_img.put_pixel(x, y, image::Rgba([215, 75, 65, 255]));
                }
            }
        }
        let erase_inner = [StickerRefinementPoint {
            x: 0.5,
            y: 0.5,
            kind: StickerRefinementKind::EraseBackground,
        }];
        apply_auto_background_cutout(&mut iso_img, 28, &erase_inner);
        assert_eq!(iso_img.get_pixel(0, 0).0, [0, 0, 0, 0]);
        assert_eq!(iso_img.get_pixel(48, 48).0, [0, 0, 0, 0]);
        assert_eq!(iso_img.get_pixel(30, 48).0, [215, 75, 65, 255]);
    }

    #[test]
    fn live_birefnet_ai_matte_runs_cleanly_when_model_and_ort_present() {
        if !crate::platform::ort_win::is_onnxruntime_available() || !is_ai_model_ready() {
            return;
        }

        let mut img = RgbaImage::from_pixel(256, 256, image::Rgba([0, 0, 0, 255]));
        for y in 48..220u32 {
            for x in 64..192u32 {
                let dx = (x as f32 - 128.0) / 56.0;
                let dy = (y as f32 - 124.0) / 76.0;
                if dx * dx + dy * dy <= 1.0 {
                    img.put_pixel(x, y, image::Rgba([210, 155, 130, 255]));
                }
            }
        }
        let dyn_img = DynamicImage::ImageRgba8(img);
        let matte = infer_ai_background_matte(&dyn_img)
            .expect("live BiRefNet_lite 512x512 inference succeeds via ort_win");
        assert_eq!((matte.width, matte.height), (512, 512));
        assert_eq!(matte.alpha.len(), 512 * 512);
        assert!(matte.logits.is_some());
        assert!(matte.alpha.iter().all(|v| v.is_finite() && (0.0..=1.0).contains(v)));
        release_ai_segmentation_resources();
    }
}
