use std::cell::RefCell;
use std::collections::VecDeque;
use std::io::{Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, mpsc};
use std::thread::{self, JoinHandle};
use std::time::{Instant, SystemTime, UNIX_EPOCH};

use image::codecs::jpeg::JpegEncoder;
use image::codecs::png::PngEncoder;
use image::{
    DynamicImage, ExtendedColorType, GrayImage, ImageEncoder, RgbaImage, imageops::FilterType,
};
use windows::Data::Pdf::{PdfDocument, PdfPageRenderOptions};
use windows::Graphics::Imaging::{BitmapPixelFormat, SoftwareBitmap};
use windows::Media::Ocr::OcrEngine;
use windows::Storage::Streams::{DataReader, DataWriter, InMemoryRandomAccessStream};
use windows::Win32::Foundation::{
    CloseHandle, E_NOTIMPL, ERROR_FILE_NOT_FOUND, ERROR_SUCCESS, HANDLE, RPC_E_CHANGED_MODE,
    S_FALSE, S_OK, VARIANT_FALSE, VARIANT_TRUE, WAIT_OBJECT_0,
};
use windows::Win32::Graphics::Direct2D::Common::{
    D2D1_ALPHA_MODE_PREMULTIPLIED, D2D1_COLOR_F, D2D1_PIXEL_FORMAT,
};
use windows::Win32::Graphics::Direct2D::{
    D2D1_DRAW_TEXT_OPTIONS_ENABLE_COLOR_FONT, D2D1_DRAW_TEXT_OPTIONS_NONE,
    D2D1_FACTORY_TYPE_SINGLE_THREADED, D2D1_RENDER_TARGET_PROPERTIES,
    D2D1_RENDER_TARGET_TYPE_DEFAULT, D2D1_TEXT_ANTIALIAS_MODE_GRAYSCALE, D2D1CreateFactory,
    ID2D1Factory, ID2D1RenderTarget,
};
use windows::Win32::Graphics::DirectWrite::{
    DWRITE_FACTORY_TYPE_SHARED, DWRITE_FONT_STRETCH_NORMAL, DWRITE_FONT_STYLE_NORMAL,
    DWRITE_FONT_WEIGHT_BOLD, DWRITE_FONT_WEIGHT_NORMAL, DWRITE_PARAGRAPH_ALIGNMENT_CENTER,
    DWRITE_TEXT_ALIGNMENT_CENTER, DWRITE_TEXT_METRICS, DWRITE_WORD_WRAPPING_NO_WRAP,
    DWRITE_WORD_WRAPPING_WRAP, DWriteCreateFactory, IDWriteFactory,
};
use windows::Win32::Graphics::Dxgi::Common::{
    DXGI_FORMAT_B8G8R8A8_UNORM, DXGI_FORMAT_R8G8B8A8_UNORM,
};
use windows::Win32::Graphics::Gdi::{
    BI_RGB, BITMAPINFO, BITMAPINFOHEADER, BitBlt, CAPTUREBLT, CreateCompatibleDC,
    CreateDIBSection, DIB_RGB_COLORS, DeleteDC, DeleteObject, GdiFlush, GetDC, GetDIBits,
    HBITMAP, HDC, HGDIOBJ, ReleaseDC, SRCCOPY, SelectObject,
};
use windows::Win32::Graphics::Imaging::{
    CLSID_WICImagingFactory, GUID_WICPixelFormat32bppPBGRA, GUID_WICPixelFormat32bppPRGBA,
    IWICBitmap, IWICImagingFactory, WICBitmapCacheOnDemand,
};
use windows::Win32::Media::Audio::{
    CALLBACK_EVENT, HWAVEIN, WAVE_FORMAT_PCM, WAVE_MAPPER, WAVEFORMATEX, WAVEHDR, WAVEINCAPSW,
    WHDR_DONE, waveInAddBuffer, waveInClose, waveInGetDevCapsW, waveInGetErrorTextW,
    waveInGetNumDevs, waveInOpen, waveInPrepareHeader, waveInReset, waveInStart, waveInStop,
    waveInUnprepareHeader,
};
use windows::Win32::Media::MediaFoundation::{
    CLSID_MSH264DecoderMFT, CLSID_MSH264EncoderMFT, CODECAPI_AVEncCommonBufferSize,
    CODECAPI_AVEncCommonMaxBitRate, CODECAPI_AVEncCommonMeanBitRate,
    CODECAPI_AVEncCommonQualityVsSpeed, CODECAPI_AVEncCommonRateControlMode,
    CODECAPI_AVEncCommonRealTime, CODECAPI_AVEncMPVDefaultBPictureCount, CODECAPI_AVEncMPVGOPSize,
    CODECAPI_AVEncVideoForceKeyFrame, CODECAPI_AVEncVideoMaxQP, CODECAPI_AVLowLatencyMode,
    ICodecAPI, IMF2DBuffer, IMF2DBuffer2, IMFActivate, IMFAttributes, IMFMediaBuffer,
    IMFMediaSource, IMFMediaType, IMFSample, IMFSinkWriter, IMFSourceReader, IMFTransform,
    MF_DEVSOURCE_ATTRIBUTE_FRIENDLY_NAME, MF_DEVSOURCE_ATTRIBUTE_SOURCE_TYPE,
    MF_DEVSOURCE_ATTRIBUTE_SOURCE_TYPE_VIDCAP_GUID,
    MF_DEVSOURCE_ATTRIBUTE_SOURCE_TYPE_VIDCAP_SYMBOLIC_LINK, MF_E_NOTACCEPTING,
    MF_E_TRANSFORM_NEED_MORE_INPUT, MF_E_TRANSFORM_STREAM_CHANGE, MF_LOW_LATENCY,
    MF_MT_AAC_AUDIO_PROFILE_LEVEL_INDICATION, MF_MT_AAC_PAYLOAD_TYPE,
    MF_MT_AUDIO_AVG_BYTES_PER_SECOND, MF_MT_AUDIO_BITS_PER_SAMPLE, MF_MT_AUDIO_BLOCK_ALIGNMENT,
    MF_MT_AUDIO_NUM_CHANNELS, MF_MT_AUDIO_SAMPLES_PER_SECOND, MF_MT_AVG_BITRATE,
    MF_MT_DEFAULT_STRIDE, MF_MT_FRAME_RATE, MF_MT_FRAME_SIZE, MF_MT_GEOMETRIC_APERTURE,
    MF_MT_INTERLACE_MODE, MF_MT_MAJOR_TYPE, MF_MT_MINIMUM_DISPLAY_APERTURE, MF_MT_MPEG2_PROFILE,
    MF_MT_PIXEL_ASPECT_RATIO, MF_MT_SUBTYPE, MF_MT_VIDEO_NOMINAL_RANGE, MF_MT_VIDEO_ROTATION,
    MF_MT_YUV_MATRIX, MF_PD_DURATION,
    MF_READWRITE_ENABLE_HARDWARE_TRANSFORMS, MF_SINK_WRITER_DISABLE_THROTTLING,
    MF_SOURCE_READER_ALL_STREAMS, MF_SOURCE_READER_ENABLE_VIDEO_PROCESSING,
    MF_SOURCE_READER_FIRST_AUDIO_STREAM, MF_SOURCE_READER_FIRST_VIDEO_STREAM,
    MF_SOURCE_READER_MEDIASOURCE, MF_SOURCE_READERF_CURRENTMEDIATYPECHANGED,
    MF_SOURCE_READERF_ENDOFSTREAM, MF_SOURCE_READERF_ERROR, MF_TRANSCODE_CONTAINERTYPE,
    MF_TRANSFORM_ASYNC, MF_TRANSFORM_ASYNC_UNLOCK, MF_VERSION, MF2DBuffer_LockFlags_Read,
    MFAudioFormat_AAC, MFAudioFormat_Float, MFAudioFormat_PCM, MFCreateAttributes,
    MFCreateMediaType, MFCreateMemoryBuffer, MFCreateSample, MFCreateSinkWriterFromURL,
    MFCreateSourceReaderFromMediaSource, MFCreateSourceReaderFromURL, MFEnumDeviceSources,
    MFMediaType_Audio, MFMediaType_Video, MFNominalRange_0_255, MFSTARTUP_NOSOCKET, MFShutdown,
    MFStartup, MFT_CATEGORY_VIDEO_ENCODER, MFT_ENUM_FLAG_SYNCMFT, MFT_MESSAGE_COMMAND_DRAIN,
    MFT_MESSAGE_COMMAND_FLUSH, MFT_MESSAGE_NOTIFY_BEGIN_STREAMING,
    MFT_MESSAGE_NOTIFY_END_OF_STREAM, MFT_MESSAGE_NOTIFY_END_STREAMING,
    MFT_MESSAGE_NOTIFY_START_OF_STREAM, MFT_OUTPUT_DATA_BUFFER,
    MFT_OUTPUT_DATA_BUFFER_FORMAT_CHANGE, MFT_OUTPUT_STREAM_CAN_PROVIDE_SAMPLES,
    MFT_OUTPUT_STREAM_INFO, MFT_OUTPUT_STREAM_PROVIDES_SAMPLES, MFT_REGISTER_TYPE_INFO,
    MFTEnumEx, MFTranscodeContainerType_MPEG4, MFVideoArea, MFVideoFormat_ARGB32,
    MFVideoFormat_H264, MFVideoFormat_NV12, MFVideoFormat_RGB32, MFVideoFormat_YUY2,
    MFVideoInterlace_Progressive, MFVideoTransferMatrix_BT601, MFVideoTransferMatrix_BT709,
    eAVEncCommonRateControlMode_CBR, eAVEncH264VProfile_Base, eAVEncH264VProfile_Main,
};
use windows::Win32::System::Com::StructuredStorage::{PROPVARIANT, PropVariantClear};
use windows::Win32::System::Com::{
    CLSCTX_INPROC_SERVER, CO_MTA_USAGE_COOKIE, COINIT_APARTMENTTHREADED, COINIT_MULTITHREADED,
    CoCreateInstance, CoDecrementMTAUsage, CoIncrementMTAUsage, CoInitializeEx, CoTaskMemFree,
    CoUninitialize,
};
use windows::Win32::System::Registry::{
    HKEY, HKEY_CURRENT_USER, KEY_READ, KEY_SET_VALUE, REG_OPTION_NON_VOLATILE, REG_SZ,
    REG_VALUE_TYPE, RegCloseKey, RegCreateKeyExW, RegDeleteValueW, RegOpenKeyExW,
    RegQueryValueExW, RegSetValueExW,
};
use windows::Win32::System::Threading::{
    CreateEventW, SetEvent, WaitForMultipleObjects,
};
use windows::Win32::System::Variant::{
    VARIANT, VARIANT_0, VARIANT_0_0, VARIANT_0_0_0, VT_BOOL, VT_I8, VT_UI4, VT_UI8, VariantClear,
};
use windows::Win32::UI::Shell::ShellExecuteW;
use windows::Win32::UI::WindowsAndMessaging::{
    GetSystemMetrics, SM_CXSCREEN, SM_CXVIRTUALSCREEN, SM_CYSCREEN, SM_CYVIRTUALSCREEN,
    SM_XVIRTUALSCREEN, SM_YVIRTUALSCREEN, SW_SHOWNORMAL,
};
use windows::core::{GUID, PCWSTR, PWSTR, w};
use windows_core::Interface;

const AUTOSTART_SUBKEY: PCWSTR = w!("Software\\Microsoft\\Windows\\CurrentVersion\\Run");
const AUTOSTART_VALUE_NAME: PCWSTR = w!("ZaloRust");

const RECORD_SAMPLE_RATE: u32 = 16_000;
const RECORD_CHANNELS: u16 = 1;
const RECORD_BITS_PER_SAMPLE: u16 = 16;
const RECORD_BUFFER_BYTES: usize = 1600; // 50 ms at 16 kHz mono 16-bit
const RECORD_BUFFER_COUNT: usize = 4;
const MAX_RECORD_DURATION_MS: u64 = 300_000;
const MAX_RECORD_SAMPLES: usize = (RECORD_SAMPLE_RATE as usize) * 300;
const LIVE_PEAK_BARS: usize = 40;

const AAC_TARGET_SAMPLE_RATE: u32 = 44_100;
const AAC_AVG_BYTES_PER_SECOND: u32 = 16_000; // 128 kbps

static TEMP_FILE_SEQ: AtomicU64 = AtomicU64::new(1);

fn to_wide_null(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

fn path_to_wide_null(path: &Path) -> Vec<u16> {
    use std::os::windows::ffi::OsStrExt;
    path.as_os_str()
        .encode_wide()
        .chain(std::iter::once(0))
        .collect()
}

struct RegKeyGuard(HKEY);

impl Drop for RegKeyGuard {
    fn drop(&mut self) {
        if !self.0.is_invalid() {
            let _ = unsafe { RegCloseKey(self.0) };
        }
    }
}

/// Checks whether the per-user Windows Run entry for ZaloRust is present and non-empty.
pub fn is_auto_start_enabled() -> bool {
    let mut hkey = HKEY::default();
    let status = unsafe {
        RegOpenKeyExW(
            HKEY_CURRENT_USER,
            AUTOSTART_SUBKEY,
            Some(0),
            KEY_READ,
            &mut hkey,
        )
    };
    if status != ERROR_SUCCESS {
        return false;
    }
    let _guard = RegKeyGuard(hkey);

    let mut val_type = REG_VALUE_TYPE::default();
    let mut cb_data = 0u32;
    let query_len = unsafe {
        RegQueryValueExW(
            hkey,
            AUTOSTART_VALUE_NAME,
            None,
            Some(&mut val_type),
            None,
            Some(&mut cb_data),
        )
    };
    if query_len != ERROR_SUCCESS || val_type != REG_SZ || cb_data < 2 {
        return false;
    }

    let mut buf = vec![0u8; cb_data as usize];
    let query_val = unsafe {
        RegQueryValueExW(
            hkey,
            AUTOSTART_VALUE_NAME,
            None,
            Some(&mut val_type),
            Some(buf.as_mut_ptr()),
            Some(&mut cb_data),
        )
    };
    if query_val != ERROR_SUCCESS || val_type != REG_SZ {
        return false;
    }

    let wide_len = (cb_data as usize / 2).min(buf.len() / 2);
    let words: Vec<u16> = buf[..wide_len * 2]
        .as_chunks::<2>()
        .0
        .iter()
        .map(|c| u16::from_le_bytes(*c))
        .take_while(|&ch| ch != 0)
        .collect();
    !String::from_utf16_lossy(&words).trim().is_empty()
}

/// Registers or removes ZaloRust from `HKCU\Software\Microsoft\Windows\CurrentVersion\Run`.
pub fn set_auto_start_enabled(enabled: bool) -> Result<(), String> {
    if enabled {
        let exe = std::env::current_exe()
            .map_err(|e| format!("Không xác định được đường dẫn ứng dụng: {e}"))?;
        let quoted = format!("\"{}\"", exe.display());
        let wide = to_wide_null(&quoted);
        let bytes = unsafe {
            std::slice::from_raw_parts(wide.as_ptr().cast::<u8>(), wide.len() * std::mem::size_of::<u16>())
        };

        let mut hkey = HKEY::default();
        let open_res = unsafe {
            RegCreateKeyExW(
                HKEY_CURRENT_USER,
                AUTOSTART_SUBKEY,
                None,
                PCWSTR::null(),
                REG_OPTION_NON_VOLATILE,
                KEY_SET_VALUE,
                None,
                &mut hkey,
                None,
            )
        };
        if open_res != ERROR_SUCCESS {
            return Err(format!(
                "Không mở được khóa Registry khởi động cùng Windows (mã lỗi {})",
                open_res.0
            ));
        }
        let _guard = RegKeyGuard(hkey);

        let set_res = unsafe {
            RegSetValueExW(hkey, AUTOSTART_VALUE_NAME, Some(0), REG_SZ, Some(bytes))
        };
        if set_res != ERROR_SUCCESS {
            return Err(format!(
                "Không ghi được cấu hình khởi động cùng Windows (mã lỗi {})",
                set_res.0
            ));
        }
        Ok(())
    } else {
        let mut hkey = HKEY::default();
        let open_res = unsafe {
            RegOpenKeyExW(
                HKEY_CURRENT_USER,
                AUTOSTART_SUBKEY,
                Some(0),
                KEY_SET_VALUE,
                &mut hkey,
            )
        };
        if open_res == ERROR_FILE_NOT_FOUND {
            return Ok(());
        }
        if open_res != ERROR_SUCCESS {
            return Err(format!(
                "Không mở được khóa Registry khởi động cùng Windows (mã lỗi {})",
                open_res.0
            ));
        }
        let _guard = RegKeyGuard(hkey);

        let del_res = unsafe { RegDeleteValueW(hkey, AUTOSTART_VALUE_NAME) };
        if del_res != ERROR_SUCCESS && del_res != ERROR_FILE_NOT_FOUND {
            return Err(format!(
                "Không xóa được cấu hình khởi động cùng Windows (mã lỗi {})",
                del_res.0
            ));
        }
        Ok(())
    }
}

#[derive(Debug, Clone)]
pub struct CapturedScreen {
    pub width: u32,
    pub height: u32,
    pub origin_x: i32,
    pub origin_y: i32,
    pub rgba: Vec<u8>,
}

struct ScreenDcGuard(HDC);
impl Drop for ScreenDcGuard {
    fn drop(&mut self) {
        if !self.0.is_invalid() {
            let _ = unsafe { ReleaseDC(None, self.0) };
        }
    }
}

struct MemDcGuard(HDC);
impl Drop for MemDcGuard {
    fn drop(&mut self) {
        if !self.0.is_invalid() {
            let _ = unsafe { DeleteDC(self.0) };
        }
    }
}

struct BitmapGuard(HBITMAP);
impl Drop for BitmapGuard {
    fn drop(&mut self) {
        if !self.0.is_invalid() {
            let _ = unsafe { DeleteObject(self.0.into()) };
        }
    }
}

struct SelectGuard {
    dc: HDC,
    prev: HGDIOBJ,
}

impl Drop for SelectGuard {
    fn drop(&mut self) {
        if !self.dc.is_invalid() && !self.prev.is_invalid() {
            let _ = unsafe { SelectObject(self.dc, self.prev) };
        }
    }
}

/// Captures the full Windows virtual desktop into an opaque top-down RGBA8 buffer.
pub fn capture_virtual_screen_rgba() -> Result<CapturedScreen, String> {
    let mut origin_x = unsafe { GetSystemMetrics(SM_XVIRTUALSCREEN) };
    let mut origin_y = unsafe { GetSystemMetrics(SM_YVIRTUALSCREEN) };
    let mut width = unsafe { GetSystemMetrics(SM_CXVIRTUALSCREEN) };
    let mut height = unsafe { GetSystemMetrics(SM_CYVIRTUALSCREEN) };

    if width <= 0 || height <= 0 {
        origin_x = 0;
        origin_y = 0;
        width = unsafe { GetSystemMetrics(SM_CXSCREEN) };
        height = unsafe { GetSystemMetrics(SM_CYSCREEN) };
    }

    if width <= 0 || height <= 0 {
        return Err("Không lấy được kích thước màn hình Windows".to_string());
    }

    let w_u32 = u32::try_from(width).map_err(|_| "Chiều rộng màn hình không hợp lệ".to_string())?;
    let h_u32 = u32::try_from(height).map_err(|_| "Chiều cao màn hình không hợp lệ".to_string())?;
    let byte_len = (w_u32 as usize)
        .checked_mul(h_u32 as usize)
        .and_then(|px| px.checked_mul(4))
        .ok_or_else(|| "Kích thước vùng đệm ảnh chụp quá lớn".to_string())?;

    let screen_dc = unsafe { GetDC(None) };
    if screen_dc.is_invalid() {
        return Err("Không truy cập được ngữ cảnh đồ họa màn hình".to_string());
    }
    let _screen_dc_guard = ScreenDcGuard(screen_dc);

    let mem_dc = unsafe { CreateCompatibleDC(Some(screen_dc)) };
    if mem_dc.is_invalid() {
        return Err("Không tạo được bộ đệm đồ họa tương thích".to_string());
    }
    let _mem_dc_guard = MemDcGuard(mem_dc);

    let mut bmi = BITMAPINFO {
        bmiHeader: BITMAPINFOHEADER {
            biSize: u32::try_from(std::mem::size_of::<BITMAPINFOHEADER>()).unwrap_or(40),
            biWidth: width,
            biHeight: -height,
            biPlanes: 1,
            biBitCount: 32,
            biCompression: BI_RGB.0,
            ..Default::default()
        },
        ..Default::default()
    };

    let mut bits_ptr: *mut core::ffi::c_void = std::ptr::null_mut();
    let hbitmap = unsafe {
        CreateDIBSection(Some(mem_dc), &bmi, DIB_RGB_COLORS, &mut bits_ptr, None, 0)
    }
    .map_err(|e| format!("Không tạo được bitmap chụp màn hình: {e}"))?;
    let _bitmap_guard = BitmapGuard(hbitmap);

    if bits_ptr.is_null() {
        return Err("Con trỏ dữ liệu bitmap chụp màn hình rỗng".to_string());
    }

    let prev_obj = unsafe { SelectObject(mem_dc, hbitmap.into()) };
    if prev_obj.is_invalid() {
        return Err("Không chọn được bitmap vào bộ đệm chụp màn hình".to_string());
    }
    let select_guard = SelectGuard {
        dc: mem_dc,
        prev: prev_obj,
    };

    unsafe {
        BitBlt(
            mem_dc,
            0,
            0,
            width,
            height,
            Some(screen_dc),
            origin_x,
            origin_y,
            SRCCOPY | CAPTUREBLT,
        )
    }
    .map_err(|e| format!("Không sao chép được nội dung màn hình: {e}"))?;

    let _ = unsafe { GdiFlush() };

    let mut rgba = vec![0u8; byte_len];
    // Unselect before GetDIBits as required by Win32 GDI.
    drop(select_guard);

    let copied_lines = unsafe {
        GetDIBits(
            mem_dc,
            hbitmap,
            0,
            h_u32,
            Some(rgba.as_mut_ptr().cast()),
            &mut bmi,
            DIB_RGB_COLORS,
        )
    };
    if copied_lines == 0 {
        let raw = unsafe { std::slice::from_raw_parts(bits_ptr.cast::<u8>(), byte_len) };
        rgba.copy_from_slice(raw);
    }

    // GDI 32bpp BI_RGB leaves alpha undefined/zeroed on opaque windows; force opaque alpha.
    for px in rgba.as_chunks_mut::<4>().0 {
        px.swap(0, 2);
        px[3] = 255;
    }

    Ok(CapturedScreen {
        width: w_u32,
        height: h_u32,
        origin_x,
        origin_y,
        rgba,
    })
}

/// Crops an `[x, y, w, h]` region from a captured virtual screen buffer.
pub fn crop_rgba(screen: &CapturedScreen, x: u32, y: u32, w: u32, h: u32) -> Option<Vec<u8>> {
    if w == 0 || h == 0 {
        return None;
    }
    let end_x = x.checked_add(w)?;
    let end_y = y.checked_add(h)?;
    if end_x > screen.width || end_y > screen.height {
        return None;
    }

    let src_stride = (screen.width as usize).checked_mul(4)?;
    let total_expected = src_stride.checked_mul(screen.height as usize)?;
    if screen.rgba.len() < total_expected {
        return None;
    }

    let row_bytes = (w as usize).checked_mul(4)?;
    let out_len = row_bytes.checked_mul(h as usize)?;
    let mut out = Vec::with_capacity(out_len);
    let x_offset = (x as usize).checked_mul(4)?;

    for row in y..end_y {
        let row_start = (row as usize) * src_stride + x_offset;
        out.extend_from_slice(&screen.rgba[row_start..row_start + row_bytes]);
    }

    Some(out)
}

/// Encodes an RGBA8 pixel buffer into PNG bytes.
pub fn encode_rgba_to_png(rgba: &[u8], w: u32, h: u32) -> Result<Vec<u8>, String> {
    if w == 0 || h == 0 {
        return Err("Kích thước ảnh PNG không hợp lệ".to_string());
    }
    let expected = (w as usize)
        .checked_mul(h as usize)
        .and_then(|px| px.checked_mul(4))
        .ok_or_else(|| "Kích thước bộ đệm RGBA bị tràn".to_string())?;
    if rgba.len() != expected {
        return Err(format!(
            "Độ dài dữ liệu RGBA không khớp kích thước ({} != {})",
            rgba.len(),
            expected
        ));
    }

    let mut out = Vec::new();
    PngEncoder::new(&mut out)
        .write_image(rgba, w, h, ExtendedColorType::Rgba8)
        .map_err(|e| format!("Không mã hóa được ảnh PNG: {e}"))?;
    Ok(out)
}

#[derive(Debug, Clone)]
pub struct RecordedVoice {
    pub bytes: Vec<u8>,
    pub duration_ms: u64,
    pub peaks: Vec<f32>,
    pub filename: String,
}

struct HandleGuard(HANDLE);
impl Drop for HandleGuard {
    fn drop(&mut self) {
        if !self.0.is_invalid() {
            let _ = unsafe { CloseHandle(self.0) };
        }
    }
}

struct WaveInGuard(HWAVEIN);
impl Drop for WaveInGuard {
    fn drop(&mut self) {
        if !self.0.is_invalid() {
            let _ = unsafe { waveInClose(self.0) };
        }
    }
}

struct SendHandle(isize);
impl SendHandle {
    fn from_handle(h: HANDLE) -> Self {
        Self(h.0 as isize)
    }

    fn as_handle(&self) -> HANDLE {
        HANDLE(self.0 as *mut core::ffi::c_void)
    }
}

fn format_wavein_error(mmr: u32) -> String {
    let mut buf = [0u16; 256];
    let ok = unsafe { waveInGetErrorTextW(mmr, &mut buf) };
    if ok == 0 {
        let text = String::from_utf16_lossy(
            &buf[..buf.iter().position(|&c| c == 0).unwrap_or(buf.len())],
        );
        if !text.trim().is_empty() {
            return text;
        }
    }
    format!("mã lỗi WinMM {mmr}")
}

fn map_wavein_open_error(mmr: u32) -> String {
    let detail = format_wavein_error(mmr);
    match mmr {
        // MMSYSERR_NODRIVER (6), MMSYSERR_BADDEVICEID (2)
        2 | 6 => "Không tìm thấy thiết bị micro khả dụng trên máy.".to_string(),
        // MMSYSERR_ALLOCATED (4)
        4 => "Micro đang được ứng dụng khác sử dụng.".to_string(),
        // MMSYSERR_NOERROR shouldn't reach here, E_ACCESSDENIED/perm hints
        _ => {
            let lower = detail.to_ascii_lowercase();
            if lower.contains("access") || lower.contains("denied") || lower.contains("permission") {
                "Không có quyền truy cập micro. Vui lòng bật quyền Micro trong Cài đặt Windows."
                    .to_string()
            } else {
                format!("Không mở được thiết bị thu âm ({detail}).")
            }
        }
    }
}

fn compute_pcm_rms_level(samples: &[i16], min_floor: f32) -> f32 {
    if samples.is_empty() {
        return min_floor;
    }
    let sum_sq: f64 = samples
        .iter()
        .map(|&s| {
            let norm = f64::from(s) / 32_768.0;
            norm * norm
        })
        .sum();
    let rms = (sum_sq / samples.len() as f64).sqrt() as f32;
    // Boost speech RMS softly into visual range while clamping strictly inside [min_floor .. 1.0].
    let scaled = (rms * 3.8).clamp(0.0, 1.0);
    (min_floor + (1.0 - min_floor) * scaled).clamp(min_floor, 1.0)
}

fn compute_pcm_waveform_peaks(samples: &[i16], bars: usize) -> Vec<f32> {
    if bars == 0 {
        return Vec::new();
    }
    if samples.is_empty() {
        return vec![0.15; bars];
    }
    let total = samples.len();
    let mut rms = Vec::with_capacity(bars);
    for i in 0..bars {
        let start = (i * total) / bars;
        let end = (((i + 1) * total) / bars).max(start + 1).min(total);
        let safe_start = start.min(total - 1);
        let slice = &samples[safe_start..end];
        let sum_sq: f64 = slice
            .iter()
            .map(|&s| {
                let norm = f64::from(s) / 32_768.0;
                norm * norm
            })
            .sum();
        rms.push((sum_sq / slice.len() as f64).sqrt() as f32);
    }
    let max_rms = rms.iter().copied().fold(0.0_f32, f32::max);
    if max_rms <= 1e-6 {
        return vec![0.15; bars];
    }
    rms.into_iter()
        .map(|v| (0.15 + 0.85 * (v / max_rms)).clamp(0.15, 1.0))
        .collect()
}

struct RecorderTiming {
    accumulated_active_ms: u64,
    active_segment_started: Option<Instant>,
}

impl RecorderTiming {
    fn new_running() -> Self {
        Self {
            accumulated_active_ms: 0,
            active_segment_started: Some(Instant::now()),
        }
    }

    fn pause(&mut self) {
        if let Some(started) = self.active_segment_started.take() {
            let delta = u64::try_from(started.elapsed().as_millis()).unwrap_or(0);
            self.accumulated_active_ms = self
                .accumulated_active_ms
                .saturating_add(delta)
                .min(MAX_RECORD_DURATION_MS);
        }
    }

    fn resume(&mut self) {
        if self.active_segment_started.is_none()
            && self.accumulated_active_ms < MAX_RECORD_DURATION_MS
        {
            self.active_segment_started = Some(Instant::now());
        }
    }

    fn freeze_at_max(&mut self) {
        self.active_segment_started = None;
        self.accumulated_active_ms = MAX_RECORD_DURATION_MS;
    }

    fn elapsed_ms(&self) -> u64 {
        let active = self
            .active_segment_started
            .map_or(0, |t| u64::try_from(t.elapsed().as_millis()).unwrap_or(0));
        self.accumulated_active_ms
            .saturating_add(active)
            .min(MAX_RECORD_DURATION_MS)
    }
}

enum RecorderControl {
    Pause(mpsc::SyncSender<Result<(), String>>),
    Resume(mpsc::SyncSender<Result<(), String>>),
}

fn append_pcm_bytes_capped(
    dst: &mut Vec<i16>,
    raw_le_bytes: &[u8],
    max_samples: usize,
) -> (usize, bool) {
    let remaining = max_samples.saturating_sub(dst.len());
    if remaining == 0 {
        return (0, true);
    }
    let start_len = dst.len();
    for pair in raw_le_bytes.as_chunks::<2>().0.iter().take(remaining) {
        dst.push(i16::from_le_bytes(*pair));
    }
    (dst.len() - start_len, dst.len() >= max_samples)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct VoiceDspConfig {
    pub noise_gate: bool,
    pub auto_gain: bool,
}

#[derive(Debug, Clone)]
pub struct VoiceDspState {
    dc_prev_x: f32,
    dc_prev_y: f32,
    gate_gain: f32,
    gate_hold_frames: u8,
    agc_rms_env: f32,
    agc_gain: f32,
}

impl Default for VoiceDspState {
    fn default() -> Self {
        Self {
            dc_prev_x: 0.0,
            dc_prev_y: 0.0,
            gate_gain: 0.08,
            gate_hold_frames: 0,
            agc_rms_env: 0.18,
            agc_gain: 1.0,
        }
    }
}

fn soft_limit_sample(x: f32) -> f32 {
    const KNEE: f32 = 0.85;
    let abs_x = x.abs();
    if abs_x <= KNEE {
        x
    } else {
        let excess = abs_x - KNEE;
        let headroom = 1.0 - KNEE;
        let compressed = KNEE + headroom * (excess / headroom).tanh();
        x.signum() * compressed.min(1.0)
    }
}

/// Applies real-time DC removal, optional smooth noise gate, and optional AGC with soft limiting.
pub fn process_voice_frame_dsp(samples: &mut [i16], state: &mut VoiceDspState, cfg: VoiceDspConfig) {
    if samples.is_empty() {
        return;
    }

    const DC_BLOCK_R: f32 = 0.995;
    const GATE_OPEN_THRESHOLD: f32 = 0.015;
    const GATE_HOLD_FRAMES: u8 = 6;
    const GATE_CLOSED_GAIN: f32 = 0.08;
    const GATE_ATTACK_STEP: f32 = (1.0 - GATE_CLOSED_GAIN) / 160.0;
    const GATE_RELEASE_STEP: f32 = (1.0 - GATE_CLOSED_GAIN) / 2400.0;
    const AGC_TARGET_RMS: f32 = 0.18;
    const AGC_MIN_GAIN: f32 = 0.5;
    const AGC_MAX_GAIN: f32 = 3.5;
    const AGC_ACTIVE_FLOOR: f32 = 0.005;
    const AGC_MAX_SLEW_UP: f32 = 0.35;
    const AGC_MAX_SLEW_DOWN: f32 = 0.50;

    let mut float_buf = Vec::with_capacity(samples.len());
    let mut dc_sum_sq = 0.0_f64;
    for &s in samples.iter() {
        let x = f32::from(s) / 32_768.0;
        let mut y = x - state.dc_prev_x + DC_BLOCK_R * state.dc_prev_y;
        if y.abs() < 1e-20 {
            y = 0.0;
        }
        state.dc_prev_x = x;
        state.dc_prev_y = y;
        float_buf.push(y);
        let yd = f64::from(y);
        dc_sum_sq += yd * yd;
    }
    let post_dc_rms = (dc_sum_sq / float_buf.len() as f64).sqrt() as f32;

    if cfg.noise_gate {
        let gate_open = if post_dc_rms >= GATE_OPEN_THRESHOLD {
            state.gate_hold_frames = GATE_HOLD_FRAMES;
            true
        } else if state.gate_hold_frames > 0 {
            state.gate_hold_frames -= 1;
            true
        } else {
            false
        };
        let target_gate = if gate_open { 1.0 } else { GATE_CLOSED_GAIN };

        for sample in &mut float_buf {
            if state.gate_gain < target_gate {
                state.gate_gain = (state.gate_gain + GATE_ATTACK_STEP).min(target_gate);
            } else if state.gate_gain > target_gate {
                state.gate_gain = (state.gate_gain - GATE_RELEASE_STEP).max(target_gate);
            }
            *sample *= state.gate_gain;
        }
    }

    if cfg.auto_gain {
        let speech_active = if cfg.noise_gate {
            post_dc_rms >= GATE_OPEN_THRESHOLD
        } else {
            post_dc_rms >= AGC_ACTIVE_FLOOR
        };

        let start_gain = state.agc_gain;
        let end_gain = if speech_active {
            let post_gate_rms = if cfg.noise_gate {
                let sum_sq: f64 = float_buf
                    .iter()
                    .map(|&v| f64::from(v) * f64::from(v))
                    .sum();
                (sum_sq / float_buf.len() as f64).sqrt() as f32
            } else {
                post_dc_rms
            };
            if post_gate_rms >= AGC_ACTIVE_FLOOR {
                state.agc_rms_env = state.agc_rms_env * 0.70 + post_gate_rms * 0.30;
                let desired = (AGC_TARGET_RMS / state.agc_rms_env.max(AGC_ACTIVE_FLOOR))
                    .clamp(AGC_MIN_GAIN, AGC_MAX_GAIN);
                let delta = (desired - start_gain).clamp(-AGC_MAX_SLEW_DOWN, AGC_MAX_SLEW_UP);
                (start_gain + delta).clamp(AGC_MIN_GAIN, AGC_MAX_GAIN)
            } else {
                start_gain
            }
        } else {
            start_gain
        };

        let len_f = float_buf.len() as f32;
        for (idx, sample) in float_buf.iter_mut().enumerate() {
            let t = (idx + 1) as f32 / len_f;
            let gain = start_gain + (end_gain - start_gain) * t;
            *sample = soft_limit_sample(*sample * gain);
        }
        state.agc_gain = end_gain;
    }

    for (dst, &val) in samples.iter_mut().zip(float_buf.iter()) {
        let clamped = val.clamp(-1.0, 1.0);
        *dst = (clamped * 32_768.0)
            .round()
            .clamp(f32::from(i16::MIN), f32::from(i16::MAX)) as i16;
    }
}

pub struct VoiceRecorder {
    timing: Arc<Mutex<RecorderTiming>>,
    duration_ms: Arc<AtomicU64>,
    paused: Arc<AtomicBool>,
    max_duration_reached: Arc<AtomicBool>,
    recent_peaks: Arc<Mutex<VecDeque<f32>>>,
    pcm_samples: Arc<Mutex<Vec<i16>>>,
    ctrl_tx: mpsc::Sender<RecorderControl>,
    ctrl_lock: Mutex<()>,
    ctrl_event: HANDLE,
    stop_event: HANDLE,
    worker: Option<JoinHandle<Result<(), String>>>,
}

unsafe impl Send for VoiceRecorder {}

/// Enumerates active Windows waveIn audio input devices as `(device_id, device_name)`.
pub fn list_audio_input_devices() -> Vec<(u32, String)> {
    let count = unsafe { waveInGetNumDevs() };
    let mut devices = Vec::with_capacity(count as usize);
    for id in 0..count {
        let mut caps = WAVEINCAPSW::default();
        let mmr = unsafe {
            waveInGetDevCapsW(
                id as usize,
                &mut caps,
                u32::try_from(std::mem::size_of::<WAVEINCAPSW>()).unwrap_or(0),
            )
        };
        if mmr == 0 {
            let sz_pname = caps.szPname;
            let end = sz_pname
                .iter()
                .position(|&c| c == 0)
                .unwrap_or(sz_pname.len());
            let name = String::from_utf16_lossy(&sz_pname[..end]).trim().to_string();
            let label = if name.is_empty() {
                format!("Micro #{}", id + 1)
            } else {
                name
            };
            devices.push((id, label));
        }
    }
    devices
}

impl VoiceRecorder {
    /// Starts capturing mono 16 kHz 16-bit PCM audio from the default Windows microphone.
    pub fn start() -> Result<Self, String> {
        Self::start_with_device(None)
    }

    /// Starts capturing mono 16 kHz 16-bit PCM audio from the chosen waveIn device ID (or `WAVE_MAPPER`).
    pub fn start_with_device(device_id: Option<u32>) -> Result<Self, String> {
        Self::start_with_options(device_id, VoiceDspConfig::default(), None)
            .map_err(|err| err.to_string())
    }

    /// Starts capturing mono 16 kHz 16-bit PCM audio with configurable DSP and non-blocking loopback feed.
    pub fn start_with_options(
        device_id: Option<u32>,
        dsp: VoiceDspConfig,
        loopback_tx: Option<std::sync::mpsc::SyncSender<Vec<f32>>>,
    ) -> anyhow::Result<Self> {
        if unsafe { waveInGetNumDevs() } == 0 {
            return Err(anyhow::anyhow!(
                "Không tìm thấy micro. Vui lòng kết nối thiết bị thu âm."
            ));
        }

        let stop_event = unsafe { CreateEventW(None, true, false, PCWSTR::null()) }
            .map_err(|e| anyhow::anyhow!("Không tạo được tín hiệu dừng ghi âm: {e}"))?;
        let ctrl_event = match unsafe { CreateEventW(None, false, false, PCWSTR::null()) } {
            Ok(h) => h,
            Err(e) => {
                let _ = unsafe { CloseHandle(stop_event) };
                return Err(anyhow::anyhow!(
                    "Không tạo được tín hiệu điều khiển ghi âm: {e}"
                ));
            }
        };
        let stop_handle_send = SendHandle::from_handle(stop_event);
        let ctrl_handle_send = SendHandle::from_handle(ctrl_event);

        let timing = Arc::new(Mutex::new(RecorderTiming::new_running()));
        let duration_ms = Arc::new(AtomicU64::new(0));
        let paused = Arc::new(AtomicBool::new(false));
        let max_duration_reached = Arc::new(AtomicBool::new(false));
        let recent_peaks = Arc::new(Mutex::new(VecDeque::from(vec![0.1_f32; LIVE_PEAK_BARS])));
        let pcm_samples = Arc::new(Mutex::new(Vec::with_capacity(RECORD_SAMPLE_RATE as usize * 10)));
        let (ctrl_tx, ctrl_rx) = mpsc::channel();

        let worker_timing = Arc::clone(&timing);
        let worker_duration = Arc::clone(&duration_ms);
        let worker_paused = Arc::clone(&paused);
        let worker_max = Arc::clone(&max_duration_reached);
        let worker_peaks = Arc::clone(&recent_peaks);
        let worker_pcm = Arc::clone(&pcm_samples);
        let (init_tx, init_rx) = mpsc::sync_channel::<Result<(), String>>(1);

        let worker = thread::Builder::new()
            .name("zalo-voice-rec".to_string())
            .spawn(move || {
                run_wavein_capture_loop(
                    device_id,
                    dsp,
                    loopback_tx,
                    stop_handle_send,
                    ctrl_handle_send,
                    ctrl_rx,
                    worker_timing,
                    worker_duration,
                    worker_paused,
                    worker_max,
                    worker_peaks,
                    worker_pcm,
                    init_tx,
                )
            })
            .map_err(|e| {
                tracing::warn!(error = %e, "Voice recording thread spawn failed");
                let _ = unsafe { CloseHandle(ctrl_event) };
                let _ = unsafe { CloseHandle(stop_event) };
                anyhow::anyhow!("Không khởi tạo được luồng ghi âm")
            })?;

        match init_rx.recv() {
            Ok(Ok(())) => Ok(Self {
                timing,
                duration_ms,
                paused,
                max_duration_reached,
                recent_peaks,
                pcm_samples,
                ctrl_tx,
                ctrl_lock: Mutex::new(()),
                ctrl_event,
                stop_event,
                worker: Some(worker),
            }),
            Ok(Err(err)) => {
                let _ = unsafe { SetEvent(stop_event) };
                let _ = worker.join();
                let _ = unsafe { CloseHandle(ctrl_event) };
                let _ = unsafe { CloseHandle(stop_event) };
                Err(anyhow::anyhow!(err))
            }
            Err(_) => {
                let _ = unsafe { SetEvent(stop_event) };
                let _ = worker.join();
                let _ = unsafe { CloseHandle(ctrl_event) };
                let _ = unsafe { CloseHandle(stop_event) };
                Err(anyhow::anyhow!(
                    "Luồng ghi âm dừng đột ngột khi khởi động."
                ))
            }
        }
    }

    fn send_control(
        &self,
        build: impl FnOnce(mpsc::SyncSender<Result<(), String>>) -> RecorderControl,
    ) -> Result<(), String> {
        let _guard = self
            .ctrl_lock
            .lock()
            .map_err(|_| "Lỗi đồng bộ bộ ghi âm.".to_string())?;
        if self.max_duration_reached.load(Ordering::Acquire) {
            return Err("Đã đạt thời lượng ghi âm tối đa (5 phút).".to_string());
        }
        let (reply_tx, reply_rx) = mpsc::sync_channel(1);
        self.ctrl_tx
            .send(build(reply_tx))
            .map_err(|_| "Phiên ghi âm đã kết thúc.".to_string())?;
        if !self.ctrl_event.is_invalid() {
            let _ = unsafe { SetEvent(self.ctrl_event) };
        }
        reply_rx
            .recv()
            .map_err(|_| "Phiên ghi âm đã kết thúc.".to_string())?
    }

    /// Pauses microphone capture without discarding buffered audio.
    pub fn pause(&self) -> Result<(), String> {
        if self.is_paused() {
            return Ok(());
        }
        self.send_control(RecorderControl::Pause)
    }

    /// Resumes microphone capture after a pause.
    pub fn resume(&self) -> Result<(), String> {
        if self.max_duration_reached.load(Ordering::Acquire) {
            return Err("Đã đạt thời lượng ghi âm tối đa (5 phút).".to_string());
        }
        if !self.is_paused() {
            return Ok(());
        }
        self.send_control(RecorderControl::Resume)
    }

    /// Returns `true` when microphone capture is currently paused.
    pub fn is_paused(&self) -> bool {
        self.paused.load(Ordering::Acquire)
    }

    /// Returns `true` when recording automatically stopped at the 5-minute safety limit.
    pub fn is_max_duration_reached(&self) -> bool {
        self.max_duration_reached.load(Ordering::Acquire)
    }

    /// Encodes the currently captured PCM buffer into WAV bytes for listen-before-send preview.
    pub fn preview_wav_bytes(&self) -> Result<Vec<u8>, String> {
        let pcm = self
            .pcm_samples
            .lock()
            .map_err(|_| "Không truy cập được dữ liệu ghi âm.".to_string())?;
        if pcm.is_empty() {
            return Err("Chưa có dữ liệu âm thanh để nghe thử.".to_string());
        }
        Ok(encode_pcm_to_wav(&pcm, RECORD_SAMPLE_RATE))
    }

    /// Returns live elapsed active recording duration in milliseconds (excluding paused intervals).
    pub fn duration_ms(&self) -> u64 {
        if self.max_duration_reached.load(Ordering::Acquire) {
            return MAX_RECORD_DURATION_MS;
        }
        let sample_ms = self.duration_ms.load(Ordering::Relaxed);
        let wall_ms = self
            .timing
            .lock()
            .map(|t| t.elapsed_ms())
            .unwrap_or(sample_ms);
        wall_ms.max(sample_ms).min(MAX_RECORD_DURATION_MS)
    }

    /// Returns a snapshot of recent live waveform bars normalized to `[0.1 .. 1.0]`.
    pub fn recent_peaks(&self) -> Vec<f32> {
        self.recent_peaks
            .lock()
            .map(|q| q.iter().copied().collect())
            .unwrap_or_else(|_| vec![0.1; LIVE_PEAK_BARS])
    }

    fn stop_capture_thread(&mut self) -> Option<thread::Result<Result<(), String>>> {
        if !self.stop_event.is_invalid() {
            let _ = unsafe { SetEvent(self.stop_event) };
        }
        let join_res = self.worker.take().map(|worker| worker.join());
        if !self.ctrl_event.is_invalid() {
            let _ = unsafe { CloseHandle(self.ctrl_event) };
            self.ctrl_event = HANDLE::default();
        }
        if !self.stop_event.is_invalid() {
            let _ = unsafe { CloseHandle(self.stop_event) };
            self.stop_event = HANDLE::default();
        }
        join_res
    }

    fn stop_raw_pcm(mut self) -> Result<(u32, Vec<i16>), String> {
        let join_res = self
            .stop_capture_thread()
            .ok_or_else(|| "Phiên ghi âm đã kết thúc.".to_string())?;
        join_res.map_err(|_| "Luồng ghi âm gặp sự cố khi kết thúc.".to_string())??;

        let pcm = self
            .pcm_samples
            .lock()
            .map_err(|_| "Không đọc được dữ liệu ghi âm.".to_string())
            .map(|mut guard| std::mem::take(&mut *guard))?;

        if pcm.is_empty() {
            return Err("Bản ghi âm quá ngắn hoặc không thu được tín hiệu micro.".to_string());
        }

        Ok((RECORD_SAMPLE_RATE, pcm))
    }

    /// Stops recording and encodes the audio to AAC `.m4a` (or `.wav` if AAC fails).
    pub fn stop(self) -> Result<RecordedVoice, String> {
        let (sample_rate, pcm) = self.stop_raw_pcm()?;

        let duration_ms = (pcm.len() as u64 * 1000) / u64::from(sample_rate);
        let peaks = compute_pcm_waveform_peaks(&pcm, LIVE_PEAK_BARS);

        match encode_pcm_to_m4a(&pcm, sample_rate) {
            Ok(bytes) => Ok(RecordedVoice {
                bytes,
                duration_ms,
                peaks,
                filename: "voice.m4a".to_string(),
            }),
            Err(_) => {
                let wav = encode_pcm_to_wav(&pcm, sample_rate);
                Ok(RecordedVoice {
                    bytes: wav,
                    duration_ms,
                    peaks,
                    filename: "voice.wav".to_string(),
                })
            }
        }
    }

    /// Cancels recording immediately and discards captured audio without encoding.
    pub fn cancel(mut self) {
        let _ = self.stop_capture_thread();
    }
}

impl Drop for VoiceRecorder {
    fn drop(&mut self) {
        let _ = self.stop_capture_thread();
    }
}

#[allow(clippy::too_many_arguments)]
fn run_wavein_capture_loop(
    device_id: Option<u32>,
    dsp: VoiceDspConfig,
    loopback_tx: Option<std::sync::mpsc::SyncSender<Vec<f32>>>,
    stop_event_send: SendHandle,
    ctrl_event_send: SendHandle,
    ctrl_rx: mpsc::Receiver<RecorderControl>,
    timing: Arc<Mutex<RecorderTiming>>,
    duration_ms: Arc<AtomicU64>,
    paused: Arc<AtomicBool>,
    max_duration_reached: Arc<AtomicBool>,
    recent_peaks: Arc<Mutex<VecDeque<f32>>>,
    pcm_samples: Arc<Mutex<Vec<i16>>>,
    init_tx: mpsc::SyncSender<Result<(), String>>,
) -> Result<(), String> {
    let stop_event = stop_event_send.as_handle();
    let ctrl_event = ctrl_event_send.as_handle();
    let data_event = match unsafe { CreateEventW(None, false, false, PCWSTR::null()) } {
        Ok(h) => h,
        Err(e) => {
            tracing::warn!(error = %e, "Audio buffer CreateEventW failed");
            let msg = "Không tạo được bộ đệm ghi âm".to_string();
            let _ = init_tx.send(Err(msg.clone()));
            return Err(msg);
        }
    };
    let _data_event_guard = HandleGuard(data_event);

    let wfx = WAVEFORMATEX {
        wFormatTag: WAVE_FORMAT_PCM as u16,
        nChannels: RECORD_CHANNELS,
        nSamplesPerSec: RECORD_SAMPLE_RATE,
        nAvgBytesPerSec: RECORD_SAMPLE_RATE * u32::from(RECORD_CHANNELS) * u32::from(RECORD_BITS_PER_SAMPLE / 8),
        nBlockAlign: RECORD_CHANNELS * (RECORD_BITS_PER_SAMPLE / 8),
        wBitsPerSample: RECORD_BITS_PER_SAMPLE,
        cbSize: 0,
    };

    let mut hwi = HWAVEIN::default();
    let target_device_id = device_id.unwrap_or(WAVE_MAPPER);
    let open_res = unsafe {
        waveInOpen(
            Some(&mut hwi),
            target_device_id,
            &wfx,
            Some(data_event.0 as usize),
            None,
            CALLBACK_EVENT,
        )
    };
    if open_res != 0 || hwi.is_invalid() {
        let msg = map_wavein_open_error(open_res);
        let _ = init_tx.send(Err(msg.clone()));
        return Err(msg);
    }
    let _wave_guard = WaveInGuard(hwi);

    struct PingPongBuf {
        hdr: Box<WAVEHDR>,
        data: Box<[u8; RECORD_BUFFER_BYTES]>,
        prepared: bool,
    }

    let mut buffers: Vec<PingPongBuf> = Vec::with_capacity(RECORD_BUFFER_COUNT);
    for _ in 0..RECORD_BUFFER_COUNT {
        let mut data = Box::new([0u8; RECORD_BUFFER_BYTES]);
        let mut hdr = Box::new(WAVEHDR {
            lpData: windows::core::PSTR(data.as_mut_ptr()),
            dwBufferLength: RECORD_BUFFER_BYTES as u32,
            ..Default::default()
        });
        let prep_res = unsafe {
            waveInPrepareHeader(
                hwi,
                hdr.as_mut(),
                u32::try_from(std::mem::size_of::<WAVEHDR>()).unwrap_or(0),
            )
        };
        if prep_res != 0 {
            for b in &mut buffers {
                if b.prepared {
                    let _ = unsafe {
                        waveInUnprepareHeader(
                            hwi,
                            b.hdr.as_mut(),
                            u32::try_from(std::mem::size_of::<WAVEHDR>()).unwrap_or(0),
                        )
                    };
                }
            }
            let msg = format!("Không chuẩn bị được bộ đệm micro ({})", format_wavein_error(prep_res));
            let _ = init_tx.send(Err(msg.clone()));
            return Err(msg);
        }
        buffers.push(PingPongBuf {
            hdr,
            data,
            prepared: true,
        });
    }

    for buf in &mut buffers {
        let add_res = unsafe {
            waveInAddBuffer(
                hwi,
                buf.hdr.as_mut(),
                u32::try_from(std::mem::size_of::<WAVEHDR>()).unwrap_or(0),
            )
        };
        if add_res != 0 {
            let _ = unsafe { waveInReset(hwi) };
            for b in &mut buffers {
                if b.prepared {
                    let _ = unsafe {
                        waveInUnprepareHeader(
                            hwi,
                            b.hdr.as_mut(),
                            u32::try_from(std::mem::size_of::<WAVEHDR>()).unwrap_or(0),
                        )
                    };
                }
            }
            let msg = format!("Không nạp được bộ đệm micro ({})", format_wavein_error(add_res));
            let _ = init_tx.send(Err(msg.clone()));
            return Err(msg);
        }
    }

    let start_res = unsafe { waveInStart(hwi) };
    if start_res != 0 {
        let _ = unsafe { waveInReset(hwi) };
        for b in &mut buffers {
            if b.prepared {
                let _ = unsafe {
                    waveInUnprepareHeader(
                        hwi,
                        b.hdr.as_mut(),
                        u32::try_from(std::mem::size_of::<WAVEHDR>()).unwrap_or(0),
                    )
                };
            }
        }
        let msg = map_wavein_open_error(start_res);
        let _ = init_tx.send(Err(msg.clone()));
        return Err(msg);
    }

    let _ = init_tx.send(Ok(()));

    let wait_handles = [stop_event, data_event, ctrl_event];
    let mut is_paused = false;
    let mut dsp_state = VoiceDspState::default();
    let mut frame_scratch: Vec<i16> = Vec::with_capacity(RECORD_BUFFER_BYTES / 2);

    let mut drain_ready_buffers = |requeue: bool| -> bool {
        let mut hit_max = false;
        for buf in &mut buffers {
            if (buf.hdr.dwFlags & WHDR_DONE) == 0 {
                continue;
            }
            let recorded = (buf.hdr.dwBytesRecorded as usize).min(buf.data.len());
            let pair_bytes = recorded - (recorded % 2);
            if pair_bytes > 0 {
                frame_scratch.clear();
                let _ = append_pcm_bytes_capped(
                    &mut frame_scratch,
                    &buf.data[..pair_bytes],
                    pair_bytes / 2,
                );
                process_voice_frame_dsp(&mut frame_scratch, &mut dsp_state, dsp);

                if let Some(ref tx) = loopback_tx
                    && !frame_scratch.is_empty()
                {
                    let f32_samples: Vec<f32> = frame_scratch
                        .iter()
                        .map(|&s| f32::from(s) / 32_768.0)
                        .collect();
                    let _ = tx.try_send(f32_samples);
                }

                let (level_opt, total_samples, capped) = match pcm_samples.lock() {
                    Ok(mut pcm) => {
                        let remaining = MAX_RECORD_SAMPLES.saturating_sub(pcm.len());
                        let added_len = frame_scratch.len().min(remaining);
                        let added_slice = &frame_scratch[..added_len];
                        pcm.extend_from_slice(added_slice);
                        let reached_cap = pcm.len() >= MAX_RECORD_SAMPLES;
                        let lvl = if !added_slice.is_empty() {
                            Some(compute_pcm_rms_level(added_slice, 0.1))
                        } else {
                            None
                        };
                        (lvl, pcm.len(), reached_cap)
                    }
                    Err(_) => (None, 0, true),
                };
                if let Some(level) = level_opt {
                    if let Ok(mut peaks) = recent_peaks.lock() {
                        if peaks.len() >= LIVE_PEAK_BARS {
                            peaks.pop_front();
                        }
                        peaks.push_back(level);
                    }
                    let ms = ((total_samples as u64 * 1000) / u64::from(RECORD_SAMPLE_RATE))
                        .min(MAX_RECORD_DURATION_MS);
                    duration_ms.store(ms, Ordering::Relaxed);
                }
                if capped {
                    hit_max = true;
                }
            }
            buf.hdr.dwBytesRecorded = 0;
            if requeue && !hit_max {
                buf.hdr.dwFlags &= !WHDR_DONE;
                let _ = unsafe {
                    waveInAddBuffer(
                        hwi,
                        buf.hdr.as_mut(),
                        u32::try_from(std::mem::size_of::<WAVEHDR>()).unwrap_or(0),
                    )
                };
            }
        }
        hit_max
    };

    loop {
        let wait = unsafe { WaitForMultipleObjects(&wait_handles, false, 100) };
        if wait == WAIT_OBJECT_0 {
            break;
        }
        if drain_ready_buffers(true) {
            max_duration_reached.store(true, Ordering::Release);
            paused.store(false, Ordering::Release);
            if let Ok(mut t) = timing.lock() {
                t.freeze_at_max();
            }
            break;
        }
        if wait.0 == WAIT_OBJECT_0.0 + 2 {
            let mut hit_max = false;
            while let Ok(cmd) = ctrl_rx.try_recv() {
                match cmd {
                    RecorderControl::Pause(reply) => {
                        if is_paused {
                            let _ = reply.send(Ok(()));
                            continue;
                        }
                        let stop_res = unsafe { waveInStop(hwi) };
                        if stop_res != 0 {
                            let _ = reply.send(Err(format!(
                                "Không tạm dừng được ghi âm ({}).",
                                format_wavein_error(stop_res)
                            )));
                        } else {
                            if drain_ready_buffers(true) {
                                hit_max = true;
                            }
                            is_paused = !hit_max;
                            paused.store(is_paused, Ordering::Release);
                            if let Ok(mut t) = timing.lock() {
                                if hit_max {
                                    t.freeze_at_max();
                                } else {
                                    t.pause();
                                }
                            }
                            let _ = reply.send(Ok(()));
                        }
                    }
                    RecorderControl::Resume(reply) => {
                        if !is_paused {
                            let _ = reply.send(Ok(()));
                            continue;
                        }
                        if hit_max || max_duration_reached.load(Ordering::Acquire) {
                            let _ = reply.send(Err(
                                "Đã đạt thời lượng ghi âm tối đa (5 phút).".to_string(),
                            ));
                            continue;
                        }
                        let start_res = unsafe { waveInStart(hwi) };
                        if start_res != 0 {
                            let _ = reply.send(Err(map_wavein_open_error(start_res)));
                        } else {
                            is_paused = false;
                            paused.store(false, Ordering::Release);
                            if let Ok(mut t) = timing.lock() {
                                t.resume();
                            }
                            let _ = reply.send(Ok(()));
                        }
                    }
                }
            }
            if hit_max {
                max_duration_reached.store(true, Ordering::Release);
                paused.store(false, Ordering::Release);
                break;
            }
        }
    }

    let _ = unsafe { waveInStop(hwi) };
    let _ = unsafe { waveInReset(hwi) };
    let _ = drain_ready_buffers(false);

    for buf in &mut buffers {
        if buf.prepared {
            let _ = unsafe {
                waveInUnprepareHeader(
                    hwi,
                    buf.hdr.as_mut(),
                    u32::try_from(std::mem::size_of::<WAVEHDR>()).unwrap_or(0),
                )
            };
            buf.prepared = false;
        }
    }

    Ok(())
}

struct ComGuard {
    should_uninit: bool,
}

impl ComGuard {
    fn init() -> Result<Self, String> {
        let hr = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) };
        if hr == S_OK || hr == S_FALSE {
            Ok(Self {
                should_uninit: true,
            })
        } else if hr == RPC_E_CHANGED_MODE {
            // Thread is already STA (e.g. UI/OLE thread); take an STA ref so COM stays
            // initialized for the full lifetime of this guard (including thread-local caches).
            let sta_hr = unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED) };
            if sta_hr == S_OK || sta_hr == S_FALSE {
                Ok(Self {
                    should_uninit: true,
                })
            } else {
                Err(format!(
                    "Không khởi tạo được COM STA (HRESULT 0x{:08X})",
                    sta_hr.0 as u32
                ))
            }
        } else {
            Err(format!("Không khởi tạo được COM (HRESULT 0x{:08X})", hr.0 as u32))
        }
    }
}

impl Drop for ComGuard {
    fn drop(&mut self) {
        if self.should_uninit {
            unsafe { CoUninitialize() };
        }
    }
}

struct MfSessionGuard;

impl MfSessionGuard {
    fn start() -> Result<Self, String> {
        unsafe { MFStartup(MF_VERSION, MFSTARTUP_NOSOCKET) }.map_err(|e| {
            tracing::warn!(error = %e, "MFStartup failed");
            "Không khởi tạo được bộ xử lý đa phương tiện".to_string()
        })?;
        Ok(Self)
    }
}

impl Drop for MfSessionGuard {
    fn drop(&mut self) {
        let _ = unsafe { MFShutdown() };
    }
}

struct TempFileGuard(PathBuf);

impl Drop for TempFileGuard {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.0);
    }
}

fn resample_pcm_linear(samples: &[i16], src_rate: u32, dst_rate: u32) -> Vec<i16> {
    if samples.is_empty() || src_rate == 0 || dst_rate == 0 {
        return Vec::new();
    }
    if src_rate == dst_rate {
        return samples.to_vec();
    }
    let out_len = ((samples.len() as u64 * u64::from(dst_rate)) / u64::from(src_rate)).max(1) as usize;
    let mut out = Vec::with_capacity(out_len);
    let step = f64::from(src_rate) / f64::from(dst_rate);
    let last_idx = samples.len() - 1;
    for i in 0..out_len {
        let src_pos = (i as f64) * step;
        let idx = (src_pos.floor() as usize).min(last_idx);
        let frac = src_pos - (idx as f64);
        let s0 = f64::from(samples[idx]);
        let s1 = f64::from(samples[(idx + 1).min(last_idx)]);
        let interp = s0 + (s1 - s0) * frac;
        out.push(interp.round().clamp(f64::from(i16::MIN), f64::from(i16::MAX)) as i16);
    }
    out
}

fn encode_pcm_to_wav(samples: &[i16], sample_rate: u32) -> Vec<u8> {
    let data_bytes = (samples.len() * 2) as u32;
    let riff_size = 36u32.saturating_add(data_bytes);
    let mut wav = Vec::with_capacity(44 + data_bytes as usize);
    wav.extend_from_slice(b"RIFF");
    wav.extend_from_slice(&riff_size.to_le_bytes());
    wav.extend_from_slice(b"WAVE");
    wav.extend_from_slice(b"fmt ");
    wav.extend_from_slice(&16u32.to_le_bytes());
    wav.extend_from_slice(&1u16.to_le_bytes()); // PCM
    wav.extend_from_slice(&1u16.to_le_bytes()); // Mono
    wav.extend_from_slice(&sample_rate.to_le_bytes());
    wav.extend_from_slice(&(sample_rate * 2).to_le_bytes());
    wav.extend_from_slice(&2u16.to_le_bytes());
    wav.extend_from_slice(&16u16.to_le_bytes());
    wav.extend_from_slice(b"data");
    wav.extend_from_slice(&data_bytes.to_le_bytes());
    for &sample in samples {
        wav.extend_from_slice(&sample.to_le_bytes());
    }
    wav
}

fn configure_aac_output_type() -> Result<IMFMediaType, String> {
    let out_type = unsafe { MFCreateMediaType() }
        .map_err(|e| format!("Không tạo được kiểu đầu ra AAC: {e}"))?;
    let out_attrs: &IMFAttributes = (&out_type).into();
    (|| -> windows::core::Result<()> {
        unsafe {
            out_attrs.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Audio)?;
            out_attrs.SetGUID(&MF_MT_SUBTYPE, &MFAudioFormat_AAC)?;
            out_attrs.SetUINT32(&MF_MT_AUDIO_BITS_PER_SAMPLE, 16)?;
            out_attrs.SetUINT32(&MF_MT_AUDIO_SAMPLES_PER_SECOND, AAC_TARGET_SAMPLE_RATE)?;
            out_attrs.SetUINT32(&MF_MT_AUDIO_NUM_CHANNELS, 1)?;
            out_attrs.SetUINT32(&MF_MT_AUDIO_AVG_BYTES_PER_SECOND, AAC_AVG_BYTES_PER_SECOND)?;
            out_attrs.SetUINT32(&MF_MT_AAC_PAYLOAD_TYPE, 0)?;
            out_attrs.SetUINT32(&MF_MT_AAC_AUDIO_PROFILE_LEVEL_INDICATION, 0x29)?;
        }
        Ok(())
    })()
    .map_err(|e| format!("Lỗi cấu hình luồng AAC: {e}"))?;
    Ok(out_type)
}

fn configure_pcm_44k_input_type() -> Result<IMFMediaType, String> {
    let in_type = unsafe { MFCreateMediaType() }
        .map_err(|e| format!("Không tạo được kiểu đầu vào PCM: {e}"))?;
    let in_attrs: &IMFAttributes = (&in_type).into();
    (|| -> windows::core::Result<()> {
        unsafe {
            in_attrs.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Audio)?;
            in_attrs.SetGUID(&MF_MT_SUBTYPE, &MFAudioFormat_PCM)?;
            in_attrs.SetUINT32(&MF_MT_AUDIO_BITS_PER_SAMPLE, 16)?;
            in_attrs.SetUINT32(&MF_MT_AUDIO_SAMPLES_PER_SECOND, AAC_TARGET_SAMPLE_RATE)?;
            in_attrs.SetUINT32(&MF_MT_AUDIO_NUM_CHANNELS, 1)?;
            in_attrs.SetUINT32(&MF_MT_AUDIO_BLOCK_ALIGNMENT, 2)?;
            in_attrs.SetUINT32(
                &MF_MT_AUDIO_AVG_BYTES_PER_SECOND,
                AAC_TARGET_SAMPLE_RATE * 2,
            )?;
        }
        Ok(())
    })()
    .map_err(|e| format!("Lỗi cấu hình đầu vào PCM: {e}"))?;
    Ok(in_type)
}

fn create_pcm_i16_mf_sample(
    chunk: &[i16],
    hns_time: i64,
    hns_dur: i64,
) -> Result<IMFSample, String> {
    let byte_len = u32::try_from(chunk.len() * 2)
        .map_err(|_| "Kích thước đoạn PCM vượt giới hạn".to_string())?;
    let buffer: IMFMediaBuffer = unsafe { MFCreateMemoryBuffer(byte_len) }
        .map_err(|e| format!("Không cấp phát được bộ đệm MF: {e}"))?;

    {
        let mut dst_ptr: *mut u8 = std::ptr::null_mut();
        unsafe { buffer.Lock(&mut dst_ptr, None, None) }
            .map_err(|e| format!("Không khóa được bộ đệm MF: {e}"))?;
        let _lock_guard = MediaBufferLockGuard { buf: &buffer };
        if dst_ptr.is_null() {
            return Err("Con trỏ bộ đệm MF rỗng".to_string());
        }
        let dst_slice = unsafe { std::slice::from_raw_parts_mut(dst_ptr, byte_len as usize) };
        for (src_s, dst_pair) in chunk.iter().zip(dst_slice.as_chunks_mut::<2>().0) {
            dst_pair.copy_from_slice(&src_s.to_le_bytes());
        }
    }
    unsafe { buffer.SetCurrentLength(byte_len) }
        .map_err(|e| format!("Không đặt được độ dài bộ đệm MF: {e}"))?;

    let sample = unsafe { MFCreateSample() }
        .map_err(|e| format!("Không tạo được IMFSample: {e}"))?;
    (|| -> windows::core::Result<()> {
        unsafe {
            sample.AddBuffer(&buffer)?;
            sample.SetSampleTime(hns_time)?;
            sample.SetSampleDuration(hns_dur)?;
        }
        Ok(())
    })()
    .map_err(|e| format!("Không cấu hình được IMFSample PCM: {e}"))?;
    Ok(sample)
}

fn encode_pcm_to_m4a(samples: &[i16], src_rate: u32) -> Result<Vec<u8>, String> {
    if samples.is_empty() {
        return Err("Không có mẫu PCM để mã hóa AAC".to_string());
    }

    let _com = ComGuard::init()?;
    let _mf = MfSessionGuard::start()?;

    let resampled = resample_pcm_linear(samples, src_rate, AAC_TARGET_SAMPLE_RATE);
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    let seq = TEMP_FILE_SEQ.fetch_add(1, Ordering::Relaxed);
    let temp_path = std::env::temp_dir().join(format!(
        "zalorust_voice_{}_{}_{}.m4a",
        std::process::id(),
        nanos,
        seq
    ));
    let _temp_guard = TempFileGuard(temp_path.clone());

    let wide_url = path_to_wide_null(&temp_path);

    {
        let writer: IMFSinkWriter = unsafe {
            MFCreateSinkWriterFromURL(PCWSTR(wide_url.as_ptr()), None, None)
        }
        .map_err(|e| format!("Không tạo được SinkWriter AAC: {e}"))?;

        let out_type = configure_aac_output_type()?;
        let stream_index = unsafe { writer.AddStream(&out_type) }
            .map_err(|e| format!("Không thêm được luồng AAC: {e}"))?;

        let in_type = configure_pcm_44k_input_type()?;
        unsafe { writer.SetInputMediaType(stream_index, &in_type, None) }
            .map_err(|e| format!("Bộ mã hóa AAC không chấp nhận định dạng PCM: {e}"))?;

        unsafe { writer.BeginWriting() }
            .map_err(|e| format!("Không bắt đầu ghi tệp AAC: {e}"))?;

        const CHUNK_FRAMES: usize = 4410;
        let mut frames_written: i64 = 0;
        for chunk in resampled.chunks(CHUNK_FRAMES) {
            let hns_time = (frames_written * 10_000_000) / i64::from(AAC_TARGET_SAMPLE_RATE);
            let hns_dur = ((chunk.len() as i64) * 10_000_000) / i64::from(AAC_TARGET_SAMPLE_RATE);
            let sample = create_pcm_i16_mf_sample(chunk, hns_time, hns_dur)?;
            unsafe { writer.WriteSample(stream_index, &sample) }
                .map_err(|e| format!("Lỗi ghi mẫu AAC: {e}"))?;

            frames_written += chunk.len() as i64;
        }

        unsafe { writer.Finalize() }
            .map_err(|e| format!("Không hoàn tất được tệp M4A: {e}"))?;
    }

    let bytes = std::fs::read(&temp_path)
        .map_err(|e| format!("Không đọc được dữ liệu M4A sau khi mã hóa: {e}"))?;
    if bytes.is_empty() {
        return Err("Tệp M4A tạo ra bị rỗng".to_string());
    }
    Ok(bytes)
}

#[derive(Debug, Clone)]
pub struct VideoProbe {
    pub duration_ms: i64,
    pub width: u32,
    pub height: u32,
    pub thumb_jpeg: Vec<u8>,
}

struct PropVariantGuard(PROPVARIANT);

impl Drop for PropVariantGuard {
    fn drop(&mut self) {
        let _ = unsafe { PropVariantClear(&mut self.0) };
    }
}

fn make_propvariant_i8(val: i64) -> PropVariantGuard {
    let mut pv = PROPVARIANT::default();
    unsafe {
        (*pv.Anonymous.Anonymous).vt = VT_I8;
        (*pv.Anonymous.Anonymous).Anonymous.hVal = val;
    }
    PropVariantGuard(pv)
}

struct MediaBufferLockGuard<'a> {
    buf: &'a IMFMediaBuffer,
}

impl Drop for MediaBufferLockGuard<'_> {
    fn drop(&mut self) {
        let _ = unsafe { self.buf.Unlock() };
    }
}

struct MediaBuffer2DLockGuard<'a> {
    buf: &'a IMF2DBuffer,
}

impl Drop for MediaBuffer2DLockGuard<'_> {
    fn drop(&mut self) {
        let _ = unsafe { self.buf.Unlock2D() };
    }
}

const MAX_VIDEO_FRAME_DIM: u32 = 1920;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct VideoFrameMetrics {
    coded_w: u32,
    coded_h: u32,
    crop_x: u32,
    crop_y: u32,
    crop_w: u32,
    crop_h: u32,
    par_num: u32,
    par_den: u32,
    rotation_cw: u16,
    abs_stride: usize,
    is_bottom_up: bool,
}

impl VideoFrameMetrics {
    fn display_dimensions(&self) -> (u32, u32) {
        let mut w = self.crop_w.max(1);
        let mut h = self.crop_h.max(1);

        if self.par_num > 0 && self.par_den > 0 && self.par_num != self.par_den {
            let ratio = f64::from(self.par_num) / f64::from(self.par_den);
            if (0.25..=4.0).contains(&ratio) {
                if self.par_num > self.par_den {
                    w = ((f64::from(w) * ratio).round() as u32).max(1);
                } else {
                    h = ((f64::from(h) / ratio).round() as u32).max(1);
                }
            }
        }

        if matches!(self.rotation_cw, 90 | 270) {
            std::mem::swap(&mut w, &mut h);
        }

        if w > MAX_VIDEO_FRAME_DIM || h > MAX_VIDEO_FRAME_DIM {
            let scale = f64::from(MAX_VIDEO_FRAME_DIM) / f64::from(w.max(h));
            w = ((f64::from(w) * scale).round() as u32).max(1);
            h = ((f64::from(h) * scale).round() as u32).max(1);
        }

        (w, h)
    }
}

fn encode_rgb_to_jpeg(rgb: &[u8], w: u32, h: u32) -> Result<Vec<u8>, String> {
    let mut out = Vec::new();
    JpegEncoder::new_with_quality(&mut out, 85)
        .write_image(rgb, w, h, ExtendedColorType::Rgb8)
        .map_err(|e| format!("Không mã hóa được ảnh thu nhỏ JPEG: {e}"))?;
    Ok(out)
}

fn generate_fallback_video_thumb_jpeg(width: u32, height: u32) -> Result<Vec<u8>, String> {
    let (tw, th) = if width > 0 && height > 0 {
        if width > 640 || height > 640 {
            let scale = 640.0 / (width.max(height) as f64);
            (
                ((width as f64 * scale).round() as u32).max(16),
                ((height as f64 * scale).round() as u32).max(16),
            )
        } else {
            (width.max(16), height.max(16))
        }
    } else {
        (320, 180)
    };
    let pixel_count = (tw as usize) * (th as usize);
    let mut rgb = Vec::with_capacity(pixel_count * 3);
    for _ in 0..pixel_count {
        rgb.extend_from_slice(&[24u8, 28, 36]);
    }
    encode_rgb_to_jpeg(&rgb, tw, th)
}

fn read_be_i32(slice: &[u8]) -> Option<i32> {
    slice
        .get(..4)
        .and_then(|s| s.try_into().ok())
        .map(i32::from_be_bytes)
}

fn read_be_u32(slice: &[u8]) -> Option<u32> {
    slice.get(..4).and_then(|s| s.try_into().ok()).map(u32::from_be_bytes)
}

fn read_be_u64(slice: &[u8]) -> Option<u64> {
    slice.get(..8).and_then(|s| s.try_into().ok()).map(u64::from_be_bytes)
}

fn parse_mp4_mvhd_payload(payload: &[u8]) -> Option<i64> {
    let version = *payload.first()?;
    match version {
        0 => {
            if payload.len() < 20 {
                return None;
            }
            let timescale = read_be_u32(&payload[12..16])?;
            let duration = read_be_u32(&payload[16..20])?;
            if timescale == 0 {
                return None;
            }
            Some(((u64::from(duration) * 1000) / u64::from(timescale)) as i64)
        }
        1 => {
            if payload.len() < 32 {
                return None;
            }
            let timescale = read_be_u32(&payload[20..24])?;
            let duration = read_be_u64(&payload[24..32])?;
            if timescale == 0 {
                return None;
            }
            Some(((u128::from(duration) * 1000) / u128::from(timescale)) as i64)
        }
        _ => None,
    }
}

fn mp4_tkhd_rotation_cw(a: i32, b: i32, c: i32, d: i32) -> u16 {
    if b > 0
        && c < 0
        && a.unsigned_abs() <= b.unsigned_abs() / 4
        && d.unsigned_abs() <= c.unsigned_abs() / 4
    {
        90
    } else if a < 0
        && d < 0
        && b.unsigned_abs() <= a.unsigned_abs() / 4
        && c.unsigned_abs() <= d.unsigned_abs() / 4
    {
        180
    } else if b < 0
        && c > 0
        && a.unsigned_abs() <= b.unsigned_abs() / 4
        && d.unsigned_abs() <= c.unsigned_abs() / 4
    {
        270
    } else {
        0
    }
}

fn parse_mp4_tkhd_rotation(payload: &[u8]) -> Option<u16> {
    let version = *payload.first()?;
    let min_len = match version {
        0 => 84,
        1 => 96,
        _ => return None,
    };
    if payload.len() < min_len {
        return None;
    }
    let matrix_off = min_len - 44;
    let a = read_be_i32(&payload[matrix_off..matrix_off + 4])?;
    let b = read_be_i32(&payload[matrix_off + 4..matrix_off + 8])?;
    let c = read_be_i32(&payload[matrix_off + 12..matrix_off + 16])?;
    let d = read_be_i32(&payload[matrix_off + 16..matrix_off + 20])?;
    Some(mp4_tkhd_rotation_cw(a, b, c, d))
}

fn parse_mp4_tkhd_info(payload: &[u8]) -> Option<(u32, u32, u16)> {
    let rot = parse_mp4_tkhd_rotation(payload)?;
    let version = *payload.first()?;
    let min_len = match version {
        0 => 84,
        1 => 96,
        _ => return None,
    };
    let w_fixed = read_be_u32(&payload[min_len - 8..min_len - 4])?;
    let h_fixed = read_be_u32(&payload[min_len - 4..min_len])?;
    let w = w_fixed >> 16;
    let h = h_fixed >> 16;
    if w == 0 || h == 0 {
        return None;
    }
    let (dw, dh) = if matches!(rot, 90 | 270) {
        (h, w)
    } else {
        (w, h)
    };
    Some((dw, dh, rot))
}

#[derive(Default)]
struct Mp4TrakScan {
    tkhd_info: Option<(u32, u32, u16)>,
    tkhd_rot: Option<u16>,
    has_hdlr: bool,
    is_vide: bool,
}

#[derive(Default)]
struct Mp4ScanResult {
    duration_ms: Option<i64>,
    vide_info: Option<(u32, u32, u16)>,
    vide_rot: Option<u16>,
    fallback_info: Option<(u32, u32, u16)>,
    fallback_rot: Option<u16>,
}

fn next_mp4_box(data: &[u8], offset: usize) -> Option<(&[u8], &[u8], usize)> {
    if offset.saturating_add(8) > data.len() {
        return None;
    }
    let size32 = read_be_u32(&data[offset..offset + 4])?;
    let box_type = &data[offset + 4..offset + 8];
    let (header_len, box_size) = if size32 == 1 {
        if offset.saturating_add(16) > data.len() {
            return None;
        }
        let size64 = read_be_u64(&data[offset + 8..offset + 16])?;
        (16usize, usize::try_from(size64).ok()?)
    } else if size32 == 0 {
        (8usize, data.len() - offset)
    } else {
        (8usize, size32 as usize)
    };
    if box_size < header_len || offset.saturating_add(box_size) > data.len() {
        return None;
    }
    Some((
        box_type,
        &data[offset + header_len..offset + box_size],
        offset + box_size,
    ))
}

fn scan_mp4_trak(data: &[u8], depth: usize, trak: &mut Mp4TrakScan) {
    if depth > 8 {
        return;
    }
    let mut offset = 0usize;
    while let Some((box_type, payload, next_offset)) = next_mp4_box(data, offset) {
        if box_type == b"tkhd" {
            if trak.tkhd_rot.is_none() {
                trak.tkhd_rot = parse_mp4_tkhd_rotation(payload);
            }
            if trak.tkhd_info.is_none() {
                trak.tkhd_info = parse_mp4_tkhd_info(payload);
            }
        } else if box_type == b"hdlr" && payload.len() >= 12 {
            trak.has_hdlr = true;
            if &payload[8..12] == b"vide" {
                trak.is_vide = true;
            }
        } else if box_type == b"mdia" {
            scan_mp4_trak(payload, depth + 1, trak);
        }
        offset = next_offset;
    }
}

fn scan_mp4_container(data: &[u8], depth: usize, out: &mut Mp4ScanResult) {
    if depth > 8 {
        return;
    }
    let mut offset = 0usize;
    while let Some((box_type, payload, next_offset)) = next_mp4_box(data, offset) {
        if box_type == b"mvhd" && out.duration_ms.is_none() {
            out.duration_ms = parse_mp4_mvhd_payload(payload);
        } else if box_type == b"trak" {
            let mut trak = Mp4TrakScan::default();
            scan_mp4_trak(payload, depth + 1, &mut trak);
            if trak.is_vide {
                if out.vide_info.is_none() {
                    out.vide_info = trak.tkhd_info;
                }
                if out.vide_rot.is_none() {
                    out.vide_rot = trak.tkhd_rot;
                }
            } else {
                if out.fallback_info.is_none() {
                    out.fallback_info = trak.tkhd_info;
                }
                if !trak.has_hdlr && out.fallback_rot.is_none() {
                    out.fallback_rot = trak.tkhd_rot;
                }
            }
        } else if box_type == b"moov" {
            scan_mp4_container(payload, depth + 1, out);
        }

        if out.duration_ms.is_some() && out.vide_info.is_some() && out.vide_rot.is_some() {
            break;
        }
        offset = next_offset;
    }
}

/// Parses ISO BMFF/MP4 `moov/mvhd` duration (ms) and optional `tkhd` dimensions without external tools.
pub fn parse_mp4_box_metadata(bytes: &[u8]) -> Option<(i64, Option<(u32, u32)>)> {
    let mut scan = Mp4ScanResult::default();
    scan_mp4_container(bytes, 0, &mut scan);
    let dims = scan.vide_info.or(scan.fallback_info).map(|(w, h, _)| (w, h));
    scan.duration_ms.map(|d| (d, dims))
}

/// Parses ISO BMFF/MP4 clockwise rotation (0/90/180/270) from the primary `vide` track's `tkhd` matrix.
pub fn parse_mp4_video_rotation_cw(bytes: &[u8]) -> Option<u16> {
    let mut scan = Mp4ScanResult::default();
    scan_mp4_container(bytes, 0, &mut scan);
    scan.vide_rot.or(scan.fallback_rot)
}

fn read_mp4_video_rotation_cw_from_file(path: &Path) -> u16 {
    const MAX_MOOV_BYTES: u64 = 64 * 1024 * 1024;
    let Ok(mut file) = std::fs::File::open(path) else {
        return 0;
    };
    let file_len = file.metadata().map(|m| m.len()).unwrap_or(0);
    let mut offset = 0u64;

    for _ in 0..1024 {
        if offset.saturating_add(8) > file_len {
            break;
        }
        let mut header = [0u8; 8];
        if file.read_exact(&mut header).is_err() {
            break;
        }
        let size32 = u32::from_be_bytes([header[0], header[1], header[2], header[3]]);
        let box_type = &header[4..8];

        let (header_len, box_size) = if size32 == 1 {
            if offset.saturating_add(16) > file_len {
                break;
            }
            let mut ext = [0u8; 8];
            if file.read_exact(&mut ext).is_err() {
                break;
            }
            (16u64, u64::from_be_bytes(ext))
        } else if size32 == 0 {
            (8u64, file_len.saturating_sub(offset))
        } else {
            (8u64, u64::from(size32))
        };

        if box_size < header_len || offset.saturating_add(box_size) > file_len {
            break;
        }

        if box_type == b"moov" {
            let payload_len = box_size - header_len;
            if payload_len > MAX_MOOV_BYTES {
                return 0;
            }
            let mut buf = vec![0u8; payload_len as usize];
            if file.read_exact(&mut buf).is_err() {
                return 0;
            }
            let mut scan = Mp4ScanResult::default();
            scan_mp4_container(&buf, 1, &mut scan);
            return scan.vide_rot.or(scan.fallback_rot).unwrap_or(0);
        }

        offset = offset.saturating_add(box_size);
        if offset >= file_len || file.seek(SeekFrom::Start(offset)).is_err() {
            break;
        }
    }

    0
}

fn mf_rotation_to_cw(rot: u32) -> u16 {
    match rot {
        90 => 90,
        180 => 180,
        270 => 270,
        _ => 0,
    }
}

fn read_mf_video_area(attrs: &IMFAttributes) -> Option<(u32, u32, u32, u32)> {
    for guid in [&MF_MT_MINIMUM_DISPLAY_APERTURE, &MF_MT_GEOMETRIC_APERTURE] {
        let mut buf = [0u8; std::mem::size_of::<MFVideoArea>()];
        let mut blob_sz = 0u32;
        if unsafe { attrs.GetBlob(guid, &mut buf, Some(&mut blob_sz)) }.is_ok()
            && blob_sz as usize == std::mem::size_of::<MFVideoArea>()
        {
            let area = unsafe { std::ptr::read_unaligned(buf.as_ptr() as *const MFVideoArea) };
            let x = area.OffsetX.value.max(0) as u32;
            let y = area.OffsetY.value.max(0) as u32;
            let Some(cx) = u32::try_from(area.Area.cx).ok().filter(|&v| v > 0) else {
                continue;
            };
            let Some(cy) = u32::try_from(area.Area.cy).ok().filter(|&v| v > 0) else {
                continue;
            };
            return Some((x, y, cx, cy));
        }
    }
    None
}

fn read_mf_par(attrs: &IMFAttributes) -> Option<(u32, u32)> {
    let packed = unsafe { attrs.GetUINT64(&MF_MT_PIXEL_ASPECT_RATIO) }.ok()?;
    let num = (packed >> 32) as u32;
    let den = (packed & 0xFFFF_FFFF) as u32;
    (num > 0 && den > 0).then_some((num, den))
}

fn read_video_format_metrics(
    reader: &IMFSourceReader,
    fallback_rotation_cw: u16,
) -> Result<VideoFrameMetrics, String> {
    let cur_type =
        unsafe { reader.GetCurrentMediaType(MF_SOURCE_READER_FIRST_VIDEO_STREAM.0 as u32) }
            .map_err(|e| format!("Không đọc được thông số khung hình video: {e}"))?;
    let cur_attrs: &IMFAttributes = (&cur_type).into();
    let native_type =
        unsafe { reader.GetNativeMediaType(MF_SOURCE_READER_FIRST_VIDEO_STREAM.0 as u32, 0) }.ok();
    let native_attrs: Option<&IMFAttributes> = native_type.as_ref().map(Into::into);

    let packed_size = unsafe { cur_attrs.GetUINT64(&MF_MT_FRAME_SIZE) }
        .map_err(|e| format!("Không lấy được kích thước khung hình video: {e}"))?;
    let coded_w = (packed_size >> 32) as u32;
    let coded_h = (packed_size & 0xFFFF_FFFF) as u32;
    if coded_w == 0 || coded_h == 0 {
        return Err("Video có kích thước khung hình bằng 0".to_string());
    }

    let (crop_x, crop_y, crop_w, crop_h) = read_mf_video_area(cur_attrs)
        .or_else(|| native_attrs.and_then(read_mf_video_area))
        .map(|(ax, ay, aw, ah)| {
            let cx = ax.min(coded_w - 1);
            let cy = ay.min(coded_h - 1);
            let cw = aw.min(coded_w - cx).max(1);
            let ch = ah.min(coded_h - cy).max(1);
            (cx, cy, cw, ch)
        })
        .unwrap_or((0, 0, coded_w, coded_h));

    let (par_num, par_den) = read_mf_par(cur_attrs)
        .or_else(|| native_attrs.and_then(read_mf_par))
        .unwrap_or((1, 1));

    let rotation_cw = native_attrs
        .and_then(|a| unsafe { a.GetUINT32(&MF_MT_VIDEO_ROTATION) }.ok())
        .or_else(|| unsafe { cur_attrs.GetUINT32(&MF_MT_VIDEO_ROTATION) }.ok())
        .map(mf_rotation_to_cw)
        .filter(|&deg| deg != 0)
        .unwrap_or(fallback_rotation_cw);

    let default_stride = unsafe { cur_attrs.GetUINT32(&MF_MT_DEFAULT_STRIDE) }
        .map(|v| v as i32)
        .unwrap_or_else(|_| -(coded_w.min(i32::MAX as u32 / 4) as i32 * 4));
    let abs_stride = (default_stride.unsigned_abs() as usize).max(coded_w as usize * 4);
    let is_bottom_up = default_stride < 0;

    Ok(VideoFrameMetrics {
        coded_w,
        coded_h,
        crop_x,
        crop_y,
        crop_w,
        crop_h,
        par_num,
        par_den,
        rotation_cw,
        abs_stride,
        is_bottom_up,
    })
}

fn bgrx_row_to_rgba(src_row: &[u8], dst_row: &mut [u8]) {
    for (src_px, dst_px) in src_row
        .as_chunks::<4>()
        .0
        .iter()
        .zip(dst_row.as_chunks_mut::<4>().0)
    {
        dst_px[0] = src_px[2];
        dst_px[1] = src_px[1];
        dst_px[2] = src_px[0];
        dst_px[3] = 255;
    }
}

fn rotate_rgba_cw(rgba: &[u8], width: u32, height: u32, rotation_cw: u16) -> (u32, u32, Vec<u8>) {
    let w = width as usize;
    let h = height as usize;
    if w == 0 || h == 0 || rgba.len() < w.saturating_mul(h).saturating_mul(4) {
        return (width, height, rgba.to_vec());
    }
    match rotation_cw {
        90 | 180 | 270 => {
            let (out_w, out_h) = if rotation_cw == 180 { (w, h) } else { (h, w) };
            let mut out = vec![0u8; out_w * out_h * 4];
            for y in 0..h {
                for x in 0..w {
                    let (out_x, out_y) = match rotation_cw {
                        90 => (h - 1 - y, x),
                        180 => (w - 1 - x, h - 1 - y),
                        _ => (y, w - 1 - x),
                    };
                    let src_idx = (y * w + x) * 4;
                    let dst_idx = (out_y * out_w + out_x) * 4;
                    out[dst_idx..dst_idx + 4].copy_from_slice(&rgba[src_idx..src_idx + 4]);
                }
            }
            (out_w as u32, out_h as u32, out)
        }
        _ => (width, height, rgba.to_vec()),
    }
}

fn copy_mf_sample_to_rgba(
    sample: &IMFSample,
    metrics: &VideoFrameMetrics,
) -> Result<Option<(u32, u32, Vec<u8>)>, String> {
    let crop_x = metrics.crop_x as usize;
    let crop_y = metrics.crop_y as usize;
    let crop_w = metrics.crop_w as usize;
    let crop_h = metrics.crop_h as usize;
    if crop_w == 0 || crop_h == 0 {
        return Ok(None);
    }

    let mut cropped_rgba = None;
    let min_crop_right_bytes = crop_x.saturating_add(crop_w).saturating_mul(4);

    if unsafe { sample.GetBufferCount() }.unwrap_or(0) == 1
        && let Ok(buf) = unsafe { sample.GetBufferByIndex(0) }
        && let Ok(buf2d) = buf.cast::<IMF2DBuffer>()
    {
        let mut scanline0: *mut u8 = std::ptr::null_mut();
        let mut pitch: i32 = 0;
        if unsafe { buf2d.Lock2D(&mut scanline0, &mut pitch) }.is_ok() {
            let _guard = MediaBuffer2DLockGuard { buf: &buf2d };
            if !scanline0.is_null() && (pitch.unsigned_abs() as usize) >= min_crop_right_bytes {
                let mut out = vec![0u8; crop_w * crop_h * 4];
                for y in 0..crop_h {
                    let row_offset = ((crop_y + y) as isize).saturating_mul(pitch as isize);
                    let src_row = unsafe {
                        let row_ptr = scanline0.offset(row_offset).add(crop_x * 4);
                        std::slice::from_raw_parts(row_ptr, crop_w * 4)
                    };
                    let dst_row = &mut out[y * crop_w * 4..(y + 1) * crop_w * 4];
                    bgrx_row_to_rgba(src_row, dst_row);
                }
                cropped_rgba = Some(out);
            }
        }
    }

    let cropped_rgba = match cropped_rgba {
        Some(buf) => buf,
        None => {
            let buffer = unsafe { sample.ConvertToContiguousBuffer() }
                .map_err(|e| format!("Không chuyển đổi được bộ đệm khung hình: {e}"))?;
            let mut ptr: *mut u8 = std::ptr::null_mut();
            let mut cur_len = 0u32;
            unsafe { buffer.Lock(&mut ptr, None, Some(&mut cur_len)) }
                .map_err(|e| format!("Không khóa được bộ đệm khung hình: {e}"))?;
            let _lock_guard = MediaBufferLockGuard { buf: &buffer };

            if ptr.is_null() {
                return Ok(None);
            }

            let coded_h = metrics.coded_h as usize;
            let min_coded_row_bytes = (metrics.coded_w as usize).saturating_mul(4);
            let row_stride = if (cur_len as usize) >= metrics.abs_stride.saturating_mul(coded_h) {
                metrics.abs_stride
            } else if (cur_len as usize) >= min_coded_row_bytes.saturating_mul(coded_h) {
                min_coded_row_bytes
            } else {
                return Ok(None);
            };

            if min_crop_right_bytes > row_stride || crop_y.saturating_add(crop_h) > coded_h {
                return Ok(None);
            }

            let raw = unsafe { std::slice::from_raw_parts(ptr, cur_len as usize) };
            let mut out = vec![0u8; crop_w * crop_h * 4];
            for y in 0..crop_h {
                let src_y = if metrics.is_bottom_up {
                    coded_h - 1 - (crop_y + y)
                } else {
                    crop_y + y
                };
                let src_row_start = src_y * row_stride + crop_x * 4;
                let src_row = &raw[src_row_start..src_row_start + crop_w * 4];
                let dst_row = &mut out[y * crop_w * 4..(y + 1) * crop_w * 4];
                bgrx_row_to_rgba(src_row, dst_row);
            }
            out
        }
    };

    let (out_w, out_h, out_rgba) =
        rotate_rgba_cw(&cropped_rgba, metrics.crop_w, metrics.crop_h, metrics.rotation_cw);
    let (target_w, target_h) = metrics.display_dimensions();
    if (out_w, out_h) != (target_w, target_h) {
        let img = RgbaImage::from_raw(out_w, out_h, out_rgba)
            .ok_or_else(|| "Không dựng được ảnh khung hình RGBA".to_string())?;
        let resized = image::imageops::resize(&img, target_w, target_h, FilterType::Triangle);
        return Ok(Some((target_w, target_h, resized.into_raw())));
    }

    Ok(Some((out_w, out_h, out_rgba)))
}

fn read_first_video_frame_rgba(
    reader: &IMFSourceReader,
    metrics: &mut VideoFrameMetrics,
    fallback_rotation_cw: u16,
) -> Result<RgbaImage, String> {
    for _ in 0..24 {
        let mut flags = 0u32;
        let mut sample_opt = None;
        unsafe {
            reader.ReadSample(
                MF_SOURCE_READER_FIRST_VIDEO_STREAM.0 as u32,
                0,
                None,
                Some(&mut flags),
                None,
                Some(&mut sample_opt),
            )
        }
        .map_err(|e| format!("Không đọc được khung hình video: {e}"))?;

        if (flags & MF_SOURCE_READERF_ERROR.0 as u32) != 0 {
            return Err("Bộ giải mã video gặp lỗi luồng dữ liệu".to_string());
        }

        if (flags & MF_SOURCE_READERF_CURRENTMEDIATYPECHANGED.0 as u32) != 0 {
            *metrics = read_video_format_metrics(reader, fallback_rotation_cw)?;
        }

        if let Some(sample) = sample_opt
            && let Some((w, h, rgba)) = copy_mf_sample_to_rgba(&sample, metrics)?
        {
            return RgbaImage::from_raw(w, h, rgba)
                .ok_or_else(|| "Không dựng được ảnh khung hình RGBA".to_string());
        }

        if (flags & MF_SOURCE_READERF_ENDOFSTREAM.0 as u32) != 0 {
            break;
        }
    }

    Err("Video không chứa khung hình giải mã được".to_string())
}

fn extract_video_via_media_foundation(path: &Path) -> Result<VideoProbe, String> {
    let _com = ComGuard::init()?;
    let _mf = MfSessionGuard::start()?;

    let mut attrs = None;
    unsafe { MFCreateAttributes(&mut attrs, 2) }
        .map_err(|e| format!("Không tạo được thuộc tính đọc video: {e}"))?;
    let attrs = attrs.ok_or_else(|| "Thuộc tính đọc video rỗng".to_string())?;
    (|| -> windows::core::Result<()> {
        unsafe {
            attrs.SetUINT32(&MF_SOURCE_READER_ENABLE_VIDEO_PROCESSING, 1)?;
            attrs.SetUINT32(&MF_READWRITE_ENABLE_HARDWARE_TRANSFORMS, 1)?;
        }
        Ok(())
    })()
    .map_err(|e| format!("Không cấu hình được bộ giải mã video: {e}"))?;

    let wide_path = path_to_wide_null(path);
    let reader: IMFSourceReader =
        unsafe { MFCreateSourceReaderFromURL(PCWSTR(wide_path.as_ptr()), &attrs) }.map_err(|e| {
            tracing::warn!(error = %e, "MFCreateSourceReaderFromURL failed");
            "Không đọc được tệp video".to_string()
        })?;

    let mut duration_ms = 0i64;
    if let Ok(prop) = unsafe {
        reader.GetPresentationAttribute(MF_SOURCE_READER_MEDIASOURCE.0 as u32, &MF_PD_DURATION)
    } {
        let guard = PropVariantGuard(prop);
        let vt = unsafe { guard.0.Anonymous.Anonymous.vt };
        if vt == VT_UI8 {
            let hns = unsafe { guard.0.Anonymous.Anonymous.Anonymous.uhVal };
            duration_ms = (hns / 10_000) as i64;
        } else if vt == VT_I8 {
            let hns = unsafe { guard.0.Anonymous.Anonymous.Anonymous.hVal };
            duration_ms = (hns / 10_000).max(0);
        }
    }

    let target_type = unsafe { MFCreateMediaType() }
        .map_err(|e| format!("Không tạo được kiểu video đầu ra: {e}"))?;
    let target_attrs: &IMFAttributes = (&target_type).into();
    (|| -> windows::core::Result<()> {
        unsafe {
            target_attrs.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Video)?;
            target_attrs.SetGUID(&MF_MT_SUBTYPE, &MFVideoFormat_RGB32)?;
        }
        Ok(())
    })()
    .map_err(|e| format!("Lỗi thiết lập định dạng RGB32: {e}"))?;

    unsafe {
        reader.SetCurrentMediaType(
            MF_SOURCE_READER_FIRST_VIDEO_STREAM.0 as u32,
            None,
            &target_type,
        )
    }
    .map_err(|e| format!("Không giải mã được luồng hình ảnh của video: {e}"))?;

    let fallback_rot = read_mp4_video_rotation_cw_from_file(path);
    let mut metrics = read_video_format_metrics(&reader, fallback_rot)?;

    let seek_ms = if duration_ms > 1000 { 500 } else { 0 };
    if seek_ms > 0 {
        let seek_guard = make_propvariant_i8(seek_ms * 10_000);
        let _ = unsafe { reader.SetCurrentPosition(&GUID::zeroed(), &seek_guard.0) };
    }

    let frame = match read_first_video_frame_rgba(&reader, &mut metrics, fallback_rot) {
        Ok(img) => img,
        Err(first_err) if seek_ms > 0 => {
            let seek_guard = make_propvariant_i8(0);
            let _ = unsafe { reader.SetCurrentPosition(&GUID::zeroed(), &seek_guard.0) };
            read_first_video_frame_rgba(&reader, &mut metrics, fallback_rot)
                .map_err(|_| first_err)?
        }
        Err(err) => return Err(err),
    };

    let frame_w = frame.width();
    let frame_h = frame.height();
    let dyn_img = DynamicImage::ImageRgba8(frame);
    let resized = if frame_w > 640 || frame_h > 640 {
        dyn_img.resize(640, 640, FilterType::Triangle)
    } else {
        dyn_img
    };
    let rgb = resized.to_rgb8();
    let thumb_jpeg = encode_rgb_to_jpeg(rgb.as_raw(), rgb.width(), rgb.height())?;

    Ok(VideoProbe {
        duration_ms,
        width: frame_w,
        height: frame_h,
        thumb_jpeg,
    })
}

/// Extracts duration, resolution, and a JPEG thumbnail (max 640px) for a video file.
/// Falls back to ISO BMFF `mvhd`/`tkhd` header parsing if Media Foundation cannot decode the codec.
pub fn extract_video_metadata_and_thumb(path: &Path) -> Result<VideoProbe, String> {
    if !path.exists() {
        return Err(format!("Không tìm thấy tệp video: {}", path.display()));
    }

    match extract_video_via_media_foundation(path) {
        Ok(probe) => Ok(probe),
        Err(mf_err) => {
            if let Ok(bytes) = std::fs::read(path)
                && let Some((duration_ms, dims)) = parse_mp4_box_metadata(&bytes)
            {
                let (width, height) = dims.unwrap_or((0, 0));
                let thumb_jpeg = generate_fallback_video_thumb_jpeg(width, height)?;
                return Ok(VideoProbe {
                    duration_ms,
                    width,
                    height,
                    thumb_jpeg,
                });
            }
            Err(mf_err)
        }
    }
}

/// Extracts a JPEG thumbnail frame (max 640px) for a video file reusing Media Foundation extraction.
pub fn extract_video_first_frame_jpeg(path: &Path) -> Option<Vec<u8>> {
    extract_video_metadata_and_thumb(path)
        .ok()
        .map(|probe| probe.thumb_jpeg)
        .filter(|bytes| !bytes.is_empty())
}

const MAX_MF_DECODED_AUDIO_SECS: usize = 60 * 60;
const LONG_MF_AUDIO_THRESHOLD_SECS: usize = 15 * 60;
const LONG_MF_AUDIO_SAMPLE_RATE: u32 = 24_000;
const MAX_MF_DECODED_SAMPLES_HARD_CAP: usize = 192_000_000;
const LONG_MF_AUDIO_TRIGGER_SAMPLES: usize = 48_000 * 2 * LONG_MF_AUDIO_THRESHOLD_SECS;

#[derive(Clone, Copy)]
struct DecodedAudioStreamFormat {
    sample_rate: u32,
    channels: u16,
    is_float: bool,
    bits_per_sample: u32,
}

fn compute_max_audio_samples(sample_rate: u32, channels: u16) -> usize {
    (sample_rate as usize)
        .saturating_mul(channels as usize)
        .saturating_mul(MAX_MF_DECODED_AUDIO_SECS)
        .min(MAX_MF_DECODED_SAMPLES_HARD_CAP)
}

fn sanitize_audio_ext_hint(ext_hint: &str) -> String {
    let clean: String = ext_hint
        .trim()
        .trim_start_matches('.')
        .chars()
        .filter(char::is_ascii_alphanumeric)
        .take(8)
        .map(|c| c.to_ascii_lowercase())
        .collect();
    if clean.is_empty() {
        "bin".to_string()
    } else {
        clean
    }
}

fn try_set_mf_audio_output(
    reader: &IMFSourceReader,
    subtype: &GUID,
    bits_per_sample: Option<u32>,
    target_rate_channels: Option<(u32, u16)>,
) -> windows::core::Result<()> {
    let target_type = unsafe { MFCreateMediaType() }?;
    let attrs: &IMFAttributes = (&target_type).into();
    unsafe {
        attrs.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Audio)?;
        attrs.SetGUID(&MF_MT_SUBTYPE, subtype)?;
        if let Some(bits) = bits_per_sample {
            attrs.SetUINT32(&MF_MT_AUDIO_BITS_PER_SAMPLE, bits)?;
        }
        if let Some((sr, ch)) = target_rate_channels {
            let ch_u32 = u32::from(ch.max(1));
            attrs.SetUINT32(&MF_MT_AUDIO_SAMPLES_PER_SECOND, sr)?;
            attrs.SetUINT32(&MF_MT_AUDIO_NUM_CHANNELS, ch_u32)?;
            if let Some(bits) = bits_per_sample {
                let block_align = ch_u32 * (bits / 8).max(1);
                attrs.SetUINT32(&MF_MT_AUDIO_BLOCK_ALIGNMENT, block_align)?;
                attrs.SetUINT32(&MF_MT_AUDIO_AVG_BYTES_PER_SECOND, sr * block_align)?;
            }
        }
        reader.SetCurrentMediaType(
            MF_SOURCE_READER_FIRST_AUDIO_STREAM.0 as u32,
            None,
            &target_type,
        )
    }
}

fn read_mf_duration_secs(reader: &IMFSourceReader) -> Option<u64> {
    let prop = unsafe {
        reader.GetPresentationAttribute(MF_SOURCE_READER_MEDIASOURCE.0 as u32, &MF_PD_DURATION)
    }
    .ok()?;
    let guard = PropVariantGuard(prop);
    let vt = unsafe { guard.0.Anonymous.Anonymous.vt };
    if vt == VT_UI8 {
        let hns = unsafe { guard.0.Anonymous.Anonymous.Anonymous.uhVal };
        Some(hns / 10_000_000)
    } else if vt == VT_I8 {
        let hns = unsafe { guard.0.Anonymous.Anonymous.Anonymous.hVal };
        (hns >= 0).then_some((hns as u64) / 10_000_000)
    } else {
        None
    }
}

struct Mono24kF32Resampler {
    src_rate: u32,
    channels: usize,
    src_pos: f64,
    prev_sample: Option<f32>,
    pending_interleaved: Vec<f32>,
}

impl Mono24kF32Resampler {
    fn new(src_rate: u32, channels: u16) -> Self {
        Self {
            src_rate: src_rate.max(1),
            channels: usize::from(channels.max(1)),
            src_pos: 0.0,
            prev_sample: None,
            pending_interleaved: Vec::new(),
        }
    }

    fn push_interleaved(&mut self, interleaved: &[f32], out: &mut Vec<f32>, max_out: usize) {
        if out.len() >= max_out || interleaved.is_empty() {
            return;
        }
        let ch = self.channels;
        let mut mono = Vec::with_capacity((self.pending_interleaved.len() + interleaved.len()) / ch + 1);
        let mut idx = 0usize;
        if !self.pending_interleaved.is_empty() {
            let need = ch.saturating_sub(self.pending_interleaved.len());
            if interleaved.len() < need {
                self.pending_interleaved.extend_from_slice(interleaved);
                return;
            }
            let mut sum = 0.0_f32;
            for &s in &self.pending_interleaved {
                sum += s;
            }
            for &s in &interleaved[..need] {
                sum += s;
            }
            mono.push(sum / ch as f32);
            self.pending_interleaved.clear();
            idx = need;
        }
        let rem = &interleaved[idx..];
        let full_frames = rem.len() / ch;
        for frame in rem[..full_frames * ch].chunks_exact(ch) {
            let sum: f32 = frame.iter().copied().sum();
            mono.push(sum / ch as f32);
        }
        let leftover = &rem[full_frames * ch..];
        if !leftover.is_empty() {
            self.pending_interleaved.extend_from_slice(leftover);
        }
        if mono.is_empty() {
            return;
        }

        if self.src_rate == LONG_MF_AUDIO_SAMPLE_RATE {
            let take = max_out.saturating_sub(out.len()).min(mono.len());
            out.extend_from_slice(&mono[..take]);
            return;
        }

        let step = f64::from(self.src_rate) / f64::from(LONG_MF_AUDIO_SAMPLE_RATE);
        while out.len() < max_out && self.src_pos < 0.0 {
            let Some(prev) = self.prev_sample else {
                self.src_pos = 0.0;
                break;
            };
            let frac = (self.src_pos + 1.0) as f32;
            out.push(prev + (mono[0] - prev) * frac);
            self.src_pos += step;
        }
        let limit = (mono.len() - 1) as f64;
        while out.len() < max_out && self.src_pos < limit {
            let i = self.src_pos.floor() as usize;
            let frac = (self.src_pos - (i as f64)) as f32;
            let s0 = mono[i];
            let s1 = mono[i + 1];
            out.push(s0 + (s1 - s0) * frac);
            self.src_pos += step;
        }
        self.prev_sample = Some(mono[mono.len() - 1]);
        self.src_pos -= mono.len() as f64;
    }

    fn finish(&mut self, out: &mut Vec<f32>, max_out: usize) {
        if out.len() < max_out
            && self.src_rate != LONG_MF_AUDIO_SAMPLE_RATE
            && self.src_pos < 0.0
            && let Some(last) = self.prev_sample
        {
            out.push(last);
        }
    }
}

fn downsample_interleaved_f32_to_mono_24k(
    samples: &[f32],
    src_rate: u32,
    channels: u16,
    max_out: usize,
) -> Vec<f32> {
    let mut out = Vec::with_capacity(
        ((samples.len() / usize::from(channels.max(1))) as u64
            * u64::from(LONG_MF_AUDIO_SAMPLE_RATE)
            / u64::from(src_rate.max(1)))
        .min(max_out as u64) as usize
            + 8,
    );
    let mut resampler = Mono24kF32Resampler::new(src_rate, channels);
    resampler.push_interleaved(samples, &mut out, max_out);
    resampler.finish(&mut out, max_out);
    out
}

fn read_mf_audio_stream_format(reader: &IMFSourceReader) -> anyhow::Result<DecodedAudioStreamFormat> {
    let cur_type =
        unsafe { reader.GetCurrentMediaType(MF_SOURCE_READER_FIRST_AUDIO_STREAM.0 as u32) }
            .map_err(|e| anyhow::anyhow!("Không đọc được thông số luồng âm thanh: {e}"))?;
    let attrs: &IMFAttributes = (&cur_type).into();

    let major = unsafe { attrs.GetGUID(&MF_MT_MAJOR_TYPE) }
        .map_err(|e| anyhow::anyhow!("Không đọc được loại luồng âm thanh: {e}"))?;
    if major != MFMediaType_Audio {
        return Err(anyhow::anyhow!("Luồng giải mã không phải âm thanh"));
    }

    let subtype = unsafe { attrs.GetGUID(&MF_MT_SUBTYPE) }
        .map_err(|e| anyhow::anyhow!("Không đọc được định dạng mẫu âm thanh: {e}"))?;
    let sample_rate = unsafe { attrs.GetUINT32(&MF_MT_AUDIO_SAMPLES_PER_SECOND) }
        .map_err(|e| anyhow::anyhow!("Không lấy được tần số lấy mẫu âm thanh: {e}"))?;
    let channels_u32 = unsafe { attrs.GetUINT32(&MF_MT_AUDIO_NUM_CHANNELS) }
        .map_err(|e| anyhow::anyhow!("Không lấy được số kênh âm thanh: {e}"))?;

    let channels = u16::try_from(channels_u32)
        .ok()
        .filter(|&c| c > 0)
        .ok_or_else(|| anyhow::anyhow!("Số kênh âm thanh không hợp lệ: {channels_u32}"))?;
    if sample_rate == 0 {
        return Err(anyhow::anyhow!("Tần số lấy mẫu âm thanh bằng 0"));
    }

    let is_float = subtype == MFAudioFormat_Float;
    let default_bits = if is_float { 32 } else { 16 };
    let bits_per_sample =
        unsafe { attrs.GetUINT32(&MF_MT_AUDIO_BITS_PER_SAMPLE) }.unwrap_or(default_bits);

    if is_float {
        if bits_per_sample != 32 {
            return Err(anyhow::anyhow!(
                "Độ sâu bit âm thanh float không được hỗ trợ: {bits_per_sample}"
            ));
        }
    } else if subtype == MFAudioFormat_PCM {
        if !matches!(bits_per_sample, 8 | 16 | 24 | 32) {
            return Err(anyhow::anyhow!(
                "Độ sâu bit âm thanh PCM không được hỗ trợ: {bits_per_sample}"
            ));
        }
    } else {
        return Err(anyhow::anyhow!(
            "Định dạng mẫu âm thanh không phải Float hoặc PCM"
        ));
    }

    Ok(DecodedAudioStreamFormat {
        sample_rate,
        channels,
        is_float,
        bits_per_sample,
    })
}

fn append_mf_audio_bytes(
    samples: &mut Vec<f32>,
    raw: &[u8],
    fmt: DecodedAudioStreamFormat,
    max_samples: usize,
) {
    let remaining = max_samples.saturating_sub(samples.len());
    if remaining == 0 {
        return;
    }

    if fmt.is_float {
        for chunk in raw.as_chunks::<4>().0.iter().take(remaining) {
            let v = f32::from_le_bytes(*chunk);
            samples.push(if v.is_finite() { v } else { 0.0 });
        }
        return;
    }

    match fmt.bits_per_sample {
        8 => {
            for &b in raw.iter().take(remaining) {
                samples.push((f32::from(b) - 128.0) / 128.0);
            }
        }
        16 => {
            for chunk in raw.as_chunks::<2>().0.iter().take(remaining) {
                samples.push(f32::from(i16::from_le_bytes(*chunk)) / 32_768.0);
            }
        }
        24 => {
            for chunk in raw.as_chunks::<3>().0.iter().take(remaining) {
                let signed = i32::from_le_bytes([0, chunk[0], chunk[1], chunk[2]]) >> 8;
                samples.push((f64::from(signed) / 8_388_608.0) as f32);
            }
        }
        32 => {
            for chunk in raw.as_chunks::<4>().0.iter().take(remaining) {
                let signed = i32::from_le_bytes(*chunk);
                samples.push((f64::from(signed) / 2_147_483_648.0) as f32);
            }
        }
        _ => {}
    }
}

fn decode_mf_audio_reader_to_f32(
    reader: &IMFSourceReader,
    prefer_pcm16: bool,
) -> anyhow::Result<(Vec<f32>, u32, u16)> {
    let duration_secs = read_mf_duration_secs(reader);
    let long_stream_hint =
        duration_secs.is_some_and(|secs| secs > LONG_MF_AUDIO_THRESHOLD_SECS as u64);
    let target_mono_24k = long_stream_hint.then_some((LONG_MF_AUDIO_SAMPLE_RATE, 1u16));

    let configure_output = |rate_ch: Option<(u32, u16)>| -> windows::core::Result<()> {
        if prefer_pcm16 {
            try_set_mf_audio_output(reader, &MFAudioFormat_PCM, Some(16), rate_ch)
                .or_else(|_| try_set_mf_audio_output(reader, &MFAudioFormat_PCM, None, rate_ch))
                .or_else(|_| try_set_mf_audio_output(reader, &MFAudioFormat_Float, None, rate_ch))
        } else {
            try_set_mf_audio_output(reader, &MFAudioFormat_Float, None, rate_ch)
                .or_else(|_| try_set_mf_audio_output(reader, &MFAudioFormat_PCM, Some(16), rate_ch))
                .or_else(|_| try_set_mf_audio_output(reader, &MFAudioFormat_PCM, None, rate_ch))
        }
    };

    if target_mono_24k.is_none() || configure_output(target_mono_24k).is_err() {
        configure_output(None).map_err(|e| {
            anyhow::anyhow!("Không thiết lập được định dạng đầu ra âm thanh MF: {e}")
        })?;
    }

    let mut fmt = read_mf_audio_stream_format(reader)?;
    let needs_downsampling = |f: DecodedAudioStreamFormat| {
        f.channels > 1 || f.sample_rate > LONG_MF_AUDIO_SAMPLE_RATE
    };
    let mut downsampling_active = long_stream_hint && needs_downsampling(fmt);
    let (mut out_sample_rate, mut out_channels) = if downsampling_active {
        (LONG_MF_AUDIO_SAMPLE_RATE, 1u16)
    } else {
        (fmt.sample_rate, fmt.channels)
    };
    let mut max_samples = compute_max_audio_samples(out_sample_rate, out_channels);
    let mut trigger_samples = (fmt.sample_rate as usize)
        .saturating_mul(fmt.channels as usize)
        .saturating_mul(LONG_MF_AUDIO_THRESHOLD_SECS)
        .min(LONG_MF_AUDIO_TRIGGER_SAMPLES);
    let mut samples = Vec::with_capacity(65_536.min(max_samples));
    let mut resampler = downsampling_active
        .then(|| Mono24kF32Resampler::new(fmt.sample_rate, fmt.channels));
    let mut chunk_scratch = Vec::new();

    loop {
        if samples.len() >= max_samples {
            break;
        }
        let mut flags = 0u32;
        let mut sample_opt = None;
        unsafe {
            reader.ReadSample(
                MF_SOURCE_READER_FIRST_AUDIO_STREAM.0 as u32,
                0,
                None,
                Some(&mut flags),
                None,
                Some(&mut sample_opt),
            )
        }
        .map_err(|e| anyhow::anyhow!("Không đọc được mẫu âm thanh từ Media Foundation: {e}"))?;

        if (flags & MF_SOURCE_READERF_ERROR.0 as u32) != 0 {
            return Err(anyhow::anyhow!(
                "Media Foundation gặp lỗi khi giải mã luồng âm thanh"
            ));
        }

        if (flags & MF_SOURCE_READERF_CURRENTMEDIATYPECHANGED.0 as u32) != 0
            && samples.is_empty()
            && let Ok(updated) = read_mf_audio_stream_format(reader)
        {
            fmt = updated;
            downsampling_active = long_stream_hint && needs_downsampling(fmt);
            if downsampling_active {
                out_sample_rate = LONG_MF_AUDIO_SAMPLE_RATE;
                out_channels = 1;
                resampler = Some(Mono24kF32Resampler::new(fmt.sample_rate, fmt.channels));
            } else {
                out_sample_rate = fmt.sample_rate;
                out_channels = fmt.channels;
                resampler = None;
            }
            max_samples = compute_max_audio_samples(out_sample_rate, out_channels);
            trigger_samples = (fmt.sample_rate as usize)
                .saturating_mul(fmt.channels as usize)
                .saturating_mul(LONG_MF_AUDIO_THRESHOLD_SECS)
                .min(LONG_MF_AUDIO_TRIGGER_SAMPLES);
        }

        if let Some(sample) = sample_opt {
            let buffer = unsafe { sample.ConvertToContiguousBuffer() }.map_err(|e| {
                anyhow::anyhow!("Không chuyển đổi được bộ đệm mẫu âm thanh: {e}")
            })?;
            let mut ptr: *mut u8 = std::ptr::null_mut();
            let mut cur_len = 0u32;
            unsafe { buffer.Lock(&mut ptr, None, Some(&mut cur_len)) }
                .map_err(|e| anyhow::anyhow!("Không khóa được bộ đệm mẫu âm thanh: {e}"))?;
            let _lock_guard = MediaBufferLockGuard { buf: &buffer };

            if !ptr.is_null() && cur_len > 0 {
                let raw = unsafe { std::slice::from_raw_parts(ptr, cur_len as usize) };
                if let Some(rs) = resampler.as_mut() {
                    chunk_scratch.clear();
                    append_mf_audio_bytes(&mut chunk_scratch, raw, fmt, usize::MAX);
                    rs.push_interleaved(&chunk_scratch, &mut samples, max_samples);
                } else {
                    let cap = if needs_downsampling(fmt) {
                        trigger_samples.saturating_add(1).min(max_samples)
                    } else {
                        max_samples
                    };
                    append_mf_audio_bytes(&mut samples, raw, fmt, cap);
                    if needs_downsampling(fmt) && samples.len() >= trigger_samples {
                        out_sample_rate = LONG_MF_AUDIO_SAMPLE_RATE;
                        out_channels = 1;
                        max_samples = compute_max_audio_samples(out_sample_rate, out_channels);
                        samples = downsample_interleaved_f32_to_mono_24k(
                            &samples,
                            fmt.sample_rate,
                            fmt.channels,
                            max_samples,
                        );
                        resampler = Some(Mono24kF32Resampler::new(fmt.sample_rate, fmt.channels));
                    }
                }
            }
        }

        if (flags & MF_SOURCE_READERF_ENDOFSTREAM.0 as u32) != 0 {
            break;
        }
    }

    if let Some(mut rs) = resampler {
        rs.finish(&mut samples, max_samples);
    }

    if samples.is_empty() {
        return Err(anyhow::anyhow!(
            "Luồng âm thanh Media Foundation không chứa mẫu giải mã được"
        ));
    }

    Ok((samples, out_sample_rate, out_channels))
}

/// Decodes audio bytes (including AMR, HE-AAC, ADTS AAC, M4A, MP3) via Windows Media Foundation
/// into interleaved `f32` PCM samples `(samples, sample_rate, channels)`.
pub fn decode_audio_via_media_foundation(
    bytes: &[u8],
    ext_hint: &str,
) -> anyhow::Result<(Vec<f32>, u32, u16)> {
    if bytes.is_empty() {
        return Err(anyhow::anyhow!("Dữ liệu âm thanh rỗng"));
    }

    let ext = sanitize_audio_ext_hint(ext_hint);
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    let seq = TEMP_FILE_SEQ.fetch_add(1, Ordering::Relaxed);
    let temp_path = std::env::temp_dir().join(format!(
        "zalorust_mf_dec_{}_{}_{}.{}",
        std::process::id(),
        nanos,
        seq,
        ext
    ));
    let _temp_guard = TempFileGuard(temp_path.clone());
    std::fs::write(&temp_path, bytes)
        .map_err(|e| anyhow::anyhow!("Không ghi được tệp âm thanh tạm: {e}"))?;

    let _com = ComGuard::init().map_err(|e| anyhow::anyhow!(e))?;
    let _mf = MfSessionGuard::start().map_err(|e| anyhow::anyhow!(e))?;

    let wide_url = path_to_wide_null(&temp_path);
    let reader: IMFSourceReader =
        unsafe { MFCreateSourceReaderFromURL(PCWSTR(wide_url.as_ptr()), None) }.map_err(|e| {
            anyhow::anyhow!("Không mở được dữ liệu âm thanh qua Media Foundation: {e}")
        })?;

    unsafe {
        let _ = reader.SetStreamSelection(MF_SOURCE_READER_ALL_STREAMS.0 as u32, false);
        reader
            .SetStreamSelection(MF_SOURCE_READER_FIRST_AUDIO_STREAM.0 as u32, true)
            .map_err(|e| anyhow::anyhow!("Không chọn được luồng âm thanh: {e}"))?;
    }

    decode_mf_audio_reader_to_f32(&reader, false)
}

fn create_d2d_wic_render_target(
    wic: &IWICImagingFactory,
    d2d: &ID2D1Factory,
    width: u32,
    height: u32,
) -> Option<(IWICBitmap, ID2D1RenderTarget, bool)> {
    let try_create = |wic_fmt: &GUID,
                      dxgi_fmt: windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT|
     -> Option<(IWICBitmap, ID2D1RenderTarget)> {
        let bmp =
            unsafe { wic.CreateBitmap(width, height, wic_fmt, WICBitmapCacheOnDemand) }.ok()?;
        let props = D2D1_RENDER_TARGET_PROPERTIES {
            r#type: D2D1_RENDER_TARGET_TYPE_DEFAULT,
            pixelFormat: D2D1_PIXEL_FORMAT {
                format: dxgi_fmt,
                alphaMode: D2D1_ALPHA_MODE_PREMULTIPLIED,
            },
            dpiX: 96.0,
            dpiY: 96.0,
            ..Default::default()
        };
        let target = unsafe { d2d.CreateWicBitmapRenderTarget(&bmp, &props) }.ok()?;
        Some((bmp, target))
    };

    if let Some((bmp, rt)) =
        try_create(&GUID_WICPixelFormat32bppPRGBA, DXGI_FORMAT_R8G8B8A8_UNORM)
    {
        Some((bmp, rt, false))
    } else {
        let (bmp, rt) =
            try_create(&GUID_WICPixelFormat32bppPBGRA, DXGI_FORMAT_B8G8R8A8_UNORM)?;
        Some((bmp, rt, true))
    }
}

fn read_unpremultiplied_rgba_from_wic_bitmap(
    bitmap: &IWICBitmap,
    width: u32,
    height: u32,
    is_bgra: bool,
) -> Option<(Vec<u8>, bool)> {
    let stride = width.checked_mul(4)?;
    let total_bytes = (stride as usize).checked_mul(height as usize)?;
    let mut rgba = vec![0u8; total_bytes];
    unsafe { bitmap.CopyPixels(std::ptr::null(), stride, &mut rgba) }.ok()?;

    let mut has_visible = false;
    for px in rgba.as_chunks_mut::<4>().0 {
        if is_bgra {
            px.swap(0, 2);
        }
        let a = px[3];
        if a == 0 {
            px[0] = 0;
            px[1] = 0;
            px[2] = 0;
        } else {
            has_visible = true;
            if a < 255 {
                let af = f32::from(a) / 255.0;
                px[0] = (f32::from(px[0]) / af).round().clamp(0.0, 255.0) as u8;
                px[1] = (f32::from(px[1]) / af).round().clamp(0.0, 255.0) as u8;
                px[2] = (f32::from(px[2]) / af).round().clamp(0.0, 255.0) as u8;
            }
        }
    }
    Some((rgba, has_visible))
}

struct D2dFactories {
    wic: IWICImagingFactory,
    d2d: ID2D1Factory,
    dwrite: IDWriteFactory,
    // Declared last so COM factories Release() before CoUninitialize() runs on thread exit.
    _com: ComGuard,
}

impl D2dFactories {
    fn init() -> Option<Self> {
        let com = ComGuard::init().ok()?;
        let wic: IWICImagingFactory =
            unsafe { CoCreateInstance(&CLSID_WICImagingFactory, None, CLSCTX_INPROC_SERVER) }
                .ok()?;
        let d2d: ID2D1Factory =
            unsafe { D2D1CreateFactory(D2D1_FACTORY_TYPE_SINGLE_THREADED, None) }.ok()?;
        let dwrite: IDWriteFactory =
            unsafe { DWriteCreateFactory(DWRITE_FACTORY_TYPE_SHARED) }.ok()?;
        Some(Self {
            wic,
            d2d,
            dwrite,
            _com: com,
        })
    }
}

thread_local! {
    static D2D_FACTORIES: RefCell<Option<D2dFactories>> = const { RefCell::new(None) };
}

fn with_thread_local_d2d_factories<R>(
    f: impl FnOnce(&IWICImagingFactory, &ID2D1Factory, &IDWriteFactory) -> Option<R>,
) -> Option<R> {
    D2D_FACTORIES
        .try_with(|cell| {
            let mut slot = cell.try_borrow_mut().ok()?;
            if slot.is_none() {
                *slot = Some(D2dFactories::init()?);
            }
            let factories = slot.as_ref()?;
            f(&factories.wic, &factories.d2d, &factories.dwrite)
        })
        .ok()
        .flatten()
}

/// Rasterizes a Unicode emoji using Windows Direct2D + DirectWrite color font (`Segoe UI Emoji`)
/// into an unpremultiplied RGBA8 buffer `(width, height, rgba)`.
pub fn rasterize_color_emoji_rgba(emoji: &str, px_size: u32) -> Option<(u32, u32, Vec<u8>)> {
    if emoji.trim().is_empty() || px_size == 0 {
        return None;
    }
    let side = px_size.clamp(8, 512);

    with_thread_local_d2d_factories(|wic, d2d, dwrite| {
        let (bitmap, rt, is_bgra) = create_d2d_wic_render_target(wic, d2d, side, side)?;

        let utf16: Vec<u16> = emoji.encode_utf16().collect();
        let side_f = side as f32;
        let create_layout =
            |font_size: f32| -> Option<windows::Win32::Graphics::DirectWrite::IDWriteTextLayout> {
                let fmt = unsafe {
                    dwrite.CreateTextFormat(
                        w!("Segoe UI Emoji"),
                        None,
                        DWRITE_FONT_WEIGHT_NORMAL,
                        DWRITE_FONT_STYLE_NORMAL,
                        DWRITE_FONT_STRETCH_NORMAL,
                        font_size,
                        w!("en-US"),
                    )
                }
                .ok()?;
                let _ = unsafe { fmt.SetTextAlignment(DWRITE_TEXT_ALIGNMENT_CENTER) };
                let _ = unsafe { fmt.SetParagraphAlignment(DWRITE_PARAGRAPH_ALIGNMENT_CENTER) };
                let _ = unsafe { fmt.SetWordWrapping(DWRITE_WORD_WRAPPING_NO_WRAP) };
                unsafe { dwrite.CreateTextLayout(&utf16, &fmt, side_f, side_f) }.ok()
            };

        let initial_font_size = (side_f * 0.78).max(6.0);
        let mut text_layout = create_layout(initial_font_size)?;
        let mut metrics = DWRITE_TEXT_METRICS::default();
        if unsafe { text_layout.GetMetrics(&mut metrics) }.is_ok() {
            let max_dim = metrics.width.max(metrics.height);
            if max_dim > side_f * 0.96 && max_dim.is_finite() {
                let scaled_font = (initial_font_size * (side_f * 0.92 / max_dim)).max(4.0);
                if let Some(shrunk) = create_layout(scaled_font) {
                    text_layout = shrunk;
                }
            }
        }

        let brush = unsafe {
            rt.CreateSolidColorBrush(
                &D2D1_COLOR_F {
                    r: 0.0,
                    g: 0.0,
                    b: 0.0,
                    a: 1.0,
                },
                None,
            )
        }
        .ok()?;

        unsafe {
            rt.BeginDraw();
            rt.Clear(Some(&D2D1_COLOR_F {
                r: 0.0,
                g: 0.0,
                b: 0.0,
                a: 0.0,
            }));
            rt.DrawTextLayout(
                Default::default(),
                &text_layout,
                &brush,
                D2D1_DRAW_TEXT_OPTIONS_ENABLE_COLOR_FONT,
            );
            rt.EndDraw(None, None).ok()?;
        }
        drop(brush);
        drop(rt);

        let (rgba, has_visible) =
            read_unpremultiplied_rgba_from_wic_bitmap(&bitmap, side, side, is_bgra)?;
        if !has_visible {
            return None;
        }
        Some((side, side, rgba))
    })
}

/// Rasterizes Vietnamese/Unicode text using Direct2D + DirectWrite (`Segoe UI`, `vi-VN`)
/// with grayscale antialiasing into a tight unpremultiplied RGBA8 buffer `(width, height, rgba)`.
pub fn rasterize_text_rgba(
    text: &str,
    px_size: f32,
    rgba: [u8; 4],
    max_width: u32,
) -> Option<(u32, u32, Vec<u8>)> {
    rasterize_text_rgba_inner(text, px_size, rgba, max_width, false, false)
}

/// Rasterizes bold centered Vietnamese/Unicode text using Direct2D + DirectWrite (`Segoe UI`, `vi-VN`)
/// into a tight unpremultiplied RGBA8 buffer `(width, height, rgba)`.
pub fn rasterize_bold_text_rgba(
    text: &str,
    px_size: f32,
    rgba: [u8; 4],
    max_width: u32,
) -> Option<(u32, u32, Vec<u8>)> {
    rasterize_text_rgba_inner(text, px_size, rgba, max_width, true, true)
}

fn rasterize_text_rgba_inner(
    text: &str,
    px_size: f32,
    rgba: [u8; 4],
    max_width: u32,
    bold: bool,
    centered: bool,
) -> Option<(u32, u32, Vec<u8>)> {
    if text.trim().is_empty() || rgba[3] == 0 {
        return None;
    }
    let font_px = if px_size.is_finite() {
        px_size.clamp(10.0, 128.0)
    } else {
        16.0
    };
    let layout_max_w = max_width.max(64) as f32;
    let layout_max_h = (font_px * 32.0).max(4096.0);
    let weight = if bold {
        DWRITE_FONT_WEIGHT_BOLD
    } else {
        DWRITE_FONT_WEIGHT_NORMAL
    };

    with_thread_local_d2d_factories(|wic, d2d, dwrite| {
        let fmt = unsafe {
            dwrite.CreateTextFormat(
                w!("Segoe UI"),
                None,
                weight,
                DWRITE_FONT_STYLE_NORMAL,
                DWRITE_FONT_STRETCH_NORMAL,
                font_px,
                w!("vi-VN"),
            )
        }
        .ok()?;
        if centered {
            let _ = unsafe { fmt.SetTextAlignment(DWRITE_TEXT_ALIGNMENT_CENTER) };
        }
        let _ = unsafe { fmt.SetWordWrapping(DWRITE_WORD_WRAPPING_WRAP) };

        let utf16: Vec<u16> = text.encode_utf16().collect();
        let text_layout =
            unsafe { dwrite.CreateTextLayout(&utf16, &fmt, layout_max_w, layout_max_h) }.ok()?;
        let mut metrics = DWRITE_TEXT_METRICS::default();
        unsafe { text_layout.GetMetrics(&mut metrics) }.ok()?;

        let content_w = metrics.width.max(metrics.widthIncludingTrailingWhitespace);
        if !content_w.is_finite()
            || !metrics.width.is_finite()
            || !metrics.height.is_finite()
            || content_w <= 0.0
            || metrics.height <= 0.0
            || (centered && metrics.width <= 0.0)
        {
            return None;
        }

        let pad_x = if bold {
            (font_px * 0.15).ceil().max(6.0)
        } else {
            4.0_f32
        };
        let pad_y = (font_px * 0.2).ceil().max(4.0);
        let (min_x, max_x) = if centered {
            (metrics.left, metrics.left + metrics.width)
        } else {
            (
                metrics.left.min(0.0),
                (metrics.left + content_w).max(content_w),
            )
        };
        let min_y = metrics.top.min(0.0);
        let max_y = (metrics.top + metrics.height).max(metrics.height);

        let origin_x = pad_x - min_x;
        let origin_y = pad_y - min_y;
        let bmp_w = (max_x - min_x + pad_x * 2.0).ceil().clamp(1.0, 4096.0) as u32;
        let bmp_h = (max_y - min_y + pad_y * 2.0).ceil().clamp(1.0, 4096.0) as u32;

        let (bitmap, rt, is_bgra) = create_d2d_wic_render_target(wic, d2d, bmp_w, bmp_h)?;
        let brush = unsafe {
            rt.CreateSolidColorBrush(
                &D2D1_COLOR_F {
                    r: f32::from(rgba[0]) / 255.0,
                    g: f32::from(rgba[1]) / 255.0,
                    b: f32::from(rgba[2]) / 255.0,
                    a: f32::from(rgba[3]) / 255.0,
                },
                None,
            )
        }
        .ok()?;

        let mut transform = Default::default();
        unsafe {
            rt.SetTextAntialiasMode(D2D1_TEXT_ANTIALIAS_MODE_GRAYSCALE);
            rt.GetTransform(&mut transform);
            transform.M11 = 1.0;
            transform.M12 = 0.0;
            transform.M21 = 0.0;
            transform.M22 = 1.0;
            transform.M31 = origin_x;
            transform.M32 = origin_y;
            rt.BeginDraw();
            rt.Clear(Some(&D2D1_COLOR_F {
                r: 0.0,
                g: 0.0,
                b: 0.0,
                a: 0.0,
            }));
            rt.SetTransform(&transform);
            rt.DrawTextLayout(
                Default::default(),
                &text_layout,
                &brush,
                D2D1_DRAW_TEXT_OPTIONS_NONE,
            );
            rt.EndDraw(None, None).ok()?;
        }
        drop(brush);
        drop(rt);

        let (pixels, has_visible) =
            read_unpremultiplied_rgba_from_wic_bitmap(&bitmap, bmp_w, bmp_h, is_bgra)?;
        if !has_visible {
            return None;
        }
        Some((bmp_w, bmp_h, pixels))
    })
}

/// Runs offline Windows WinRT OCR (`Windows.Media.Ocr.OcrEngine`) on an RGBA8 pixel buffer.
pub fn recognize_text_from_rgba_windows(
    rgba: &[u8],
    width: u32,
    height: u32,
) -> anyhow::Result<String> {
    if width == 0 || height == 0 {
        return Err(anyhow::anyhow!("Kích thước ảnh OCR không hợp lệ"));
    }
    let expected = (width as usize)
        .checked_mul(height as usize)
        .and_then(|px| px.checked_mul(4))
        .ok_or_else(|| anyhow::anyhow!("Kích thước bộ đệm ảnh OCR vượt giới hạn"))?;
    if rgba.len() != expected {
        return Err(anyhow::anyhow!(
            "Độ dài bộ đệm RGBA ({}) không khớp kích thước {}x{}",
            rgba.len(),
            width,
            height
        ));
    }
    let w_i32 = i32::try_from(width)
        .map_err(|_| anyhow::anyhow!("Chiều rộng ảnh OCR vượt giới hạn"))?;
    let h_i32 = i32::try_from(height)
        .map_err(|_| anyhow::anyhow!("Chiều cao ảnh OCR vượt giới hạn"))?;

    let _com = ComGuard::init().map_err(|e| anyhow::anyhow!(e))?;
    let _mta = MtaGuard::acquire().map_err(|e| anyhow::anyhow!(e))?;

    let engine = OcrEngine::TryCreateFromUserProfileLanguages().map_err(|_| {
        anyhow::anyhow!("Chưa cài đặt gói nhận diện ngôn ngữ OCR trên Windows.")
    })?;

    let writer = DataWriter::new()
        .map_err(|e| anyhow::anyhow!("Không tạo được DataWriter OCR: {e}"))?;
    writer
        .WriteBytes(rgba)
        .map_err(|e| anyhow::anyhow!("Không ghi được dữ liệu ảnh OCR: {e}"))?;
    let buf = writer
        .DetachBuffer()
        .map_err(|e| anyhow::anyhow!("Không tách được bộ đệm ảnh OCR: {e}"))?;

    let bitmap = SoftwareBitmap::CreateCopyFromBuffer(&buf, BitmapPixelFormat::Rgba8, w_i32, h_i32)
        .map_err(|e| anyhow::anyhow!("Không tạo được SoftwareBitmap cho OCR: {e}"))?;

    let result = engine
        .RecognizeAsync(&bitmap)
        .map_err(|e| anyhow::anyhow!("Không khởi chạy được tác vụ OCR: {e}"))?
        .join()
        .map_err(|e| anyhow::anyhow!("Lỗi nhận diện văn bản OCR: {e}"))?;

    let mut lines_out = Vec::new();
    if let Ok(lines) = result.Lines() {
        for line in &lines {
            if let Ok(line_text) = line.Text() {
                let s = line_text.to_string();
                let trimmed = s.trim();
                if !trimmed.is_empty() {
                    lines_out.push(trimmed.to_string());
                }
            }
        }
    }

    if lines_out.is_empty() {
        let fallback = result.Text().map(|h| h.to_string()).unwrap_or_default();
        Ok(fallback.trim().to_string())
    } else {
        Ok(lines_out.join("\n"))
    }
}

/// Opens an image file from disk and runs offline Windows WinRT OCR on its RGBA8 pixels.
pub fn recognize_text_from_image_file(path: &Path) -> anyhow::Result<String> {
    if !path.is_file() {
        return Err(anyhow::anyhow!("Không tìm thấy tệp ảnh OCR: {}", path.display()));
    }
    let img = image::open(path)
        .map_err(|e| anyhow::anyhow!("Không mở được tệp ảnh OCR: {e}"))?;
    let rgba = img.to_rgba8();
    let (width, height) = rgba.dimensions();
    recognize_text_from_rgba_windows(rgba.as_raw(), width, height)
}

struct MtaGuard(CO_MTA_USAGE_COOKIE);
unsafe impl Send for MtaGuard {}

impl MtaGuard {
    fn acquire() -> Result<Self, String> {
        let cookie = unsafe { CoIncrementMTAUsage() }
            .map_err(|e| format!("Không khởi tạo được COM MTA: {e}"))?;
        Ok(Self(cookie))
    }
}

impl Drop for MtaGuard {
    fn drop(&mut self) {
        if !self.0.is_invalid() {
            let _ = unsafe { CoDecrementMTAUsage(self.0) };
        }
    }
}

#[derive(Debug, Clone)]
pub struct DecodedVideoFrame {
    pub pts_ms: i64,
    pub width: u32,
    pub height: u32,
    pub rgba: Vec<u8>,
}

/// Streaming Media Foundation video decoder outputting top-down RGBA8 frames with millisecond timestamps.
pub struct VideoPlayerDecoder {
    reader: IMFSourceReader,
    _mf: MfSessionGuard,
    _mta: MtaGuard,
    duration_ms: i64,
    metrics: VideoFrameMetrics,
    fallback_rotation_cw: u16,
}

unsafe impl Send for VideoPlayerDecoder {}

impl VideoPlayerDecoder {
    pub fn open(path: &Path) -> Result<Self, String> {
        if !path.exists() {
            return Err(format!("Không tìm thấy tệp video: {}", path.display()));
        }
        let mta = MtaGuard::acquire()?;
        let mf = MfSessionGuard::start()?;

        let mut attrs = None;
        unsafe { MFCreateAttributes(&mut attrs, 2) }
            .map_err(|e| format!("Không tạo được thuộc tính đọc video: {e}"))?;
        let attrs = attrs.ok_or_else(|| "Thuộc tính đọc video rỗng".to_string())?;
        (|| -> windows::core::Result<()> {
            unsafe {
                attrs.SetUINT32(&MF_SOURCE_READER_ENABLE_VIDEO_PROCESSING, 1)?;
                attrs.SetUINT32(&MF_READWRITE_ENABLE_HARDWARE_TRANSFORMS, 1)?;
            }
            Ok(())
        })()
        .map_err(|e| format!("Không cấu hình được bộ giải mã video: {e}"))?;

        let wide_path = path_to_wide_null(path);
        let reader: IMFSourceReader =
            unsafe { MFCreateSourceReaderFromURL(PCWSTR(wide_path.as_ptr()), &attrs) }
                .map_err(|e| format!("Không mở được tệp video: {e}"))?;

        unsafe {
            let _ = reader.SetStreamSelection(MF_SOURCE_READER_ALL_STREAMS.0 as u32, false);
            reader
                .SetStreamSelection(MF_SOURCE_READER_FIRST_VIDEO_STREAM.0 as u32, true)
                .map_err(|e| format!("Video không có luồng hình ảnh hợp lệ: {e}"))?;
        }

        let mut duration_ms = 0i64;
        if let Ok(prop) = unsafe {
            reader.GetPresentationAttribute(MF_SOURCE_READER_MEDIASOURCE.0 as u32, &MF_PD_DURATION)
        } {
            let guard = PropVariantGuard(prop);
            let vt = unsafe { guard.0.Anonymous.Anonymous.vt };
            if vt == VT_UI8 {
                let hns = unsafe { guard.0.Anonymous.Anonymous.Anonymous.uhVal };
                duration_ms = (hns / 10_000) as i64;
            } else if vt == VT_I8 {
                let hns = unsafe { guard.0.Anonymous.Anonymous.Anonymous.hVal };
                duration_ms = (hns / 10_000).max(0);
            }
        }

        let target_type = unsafe { MFCreateMediaType() }
            .map_err(|e| format!("Không tạo được kiểu video đầu ra: {e}"))?;
        let target_attrs: &IMFAttributes = (&target_type).into();
        (|| -> windows::core::Result<()> {
            unsafe {
                target_attrs.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Video)?;
                target_attrs.SetGUID(&MF_MT_SUBTYPE, &MFVideoFormat_RGB32)?;
            }
            Ok(())
        })()
        .map_err(|e| format!("Lỗi thiết lập định dạng RGB32: {e}"))?;

        unsafe {
            reader.SetCurrentMediaType(
                MF_SOURCE_READER_FIRST_VIDEO_STREAM.0 as u32,
                None,
                &target_type,
            )
        }
        .map_err(|e| format!("Không giải mã được luồng hình ảnh của video: {e}"))?;

        let fallback_rotation_cw = read_mp4_video_rotation_cw_from_file(path);
        let metrics = read_video_format_metrics(&reader, fallback_rotation_cw)?;

        Ok(Self {
            reader,
            _mf: mf,
            _mta: mta,
            duration_ms,
            metrics,
            fallback_rotation_cw,
        })
    }

    pub fn duration_ms(&self) -> i64 {
        self.duration_ms
    }

    pub fn width(&self) -> u32 {
        self.metrics.display_dimensions().0
    }

    pub fn height(&self) -> u32 {
        self.metrics.display_dimensions().1
    }

    pub fn seek_ms(&mut self, pos_ms: i64) -> Result<(), String> {
        let clamped_ms = if self.duration_ms > 0 {
            pos_ms.clamp(0, self.duration_ms)
        } else {
            pos_ms.max(0)
        };
        let prop = make_propvariant_i8(clamped_ms.saturating_mul(10_000));
        unsafe { self.reader.SetCurrentPosition(&GUID::zeroed(), &prop.0) }
            .map_err(|e| format!("Không tua được video: {e}"))
    }

    pub fn read_next_frame(&mut self) -> Result<Option<DecodedVideoFrame>, String> {
        for _ in 0..64 {
            let mut flags = 0u32;
            let mut timestamp_hns = 0i64;
            let mut sample_opt = None;
            unsafe {
                self.reader.ReadSample(
                    MF_SOURCE_READER_FIRST_VIDEO_STREAM.0 as u32,
                    0,
                    None,
                    Some(&mut flags),
                    Some(&mut timestamp_hns),
                    Some(&mut sample_opt),
                )
            }
            .map_err(|e| format!("Không đọc được khung hình video: {e}"))?;

            if (flags & MF_SOURCE_READERF_ERROR.0 as u32) != 0 {
                return Err("Bộ giải mã video gặp lỗi luồng dữ liệu".to_string());
            }

            if (flags & MF_SOURCE_READERF_CURRENTMEDIATYPECHANGED.0 as u32) != 0
                && let Ok(updated) =
                    read_video_format_metrics(&self.reader, self.fallback_rotation_cw)
            {
                self.metrics = updated;
            }

            if let Some(sample) = sample_opt
                && let Some((w, h, rgba)) = copy_mf_sample_to_rgba(&sample, &self.metrics)?
            {
                let pts_ms = (timestamp_hns / 10_000).max(0);
                return Ok(Some(DecodedVideoFrame {
                    pts_ms,
                    width: w,
                    height: h,
                    rgba,
                }));
            }

            if (flags & MF_SOURCE_READERF_ENDOFSTREAM.0 as u32) != 0 {
                return Ok(None);
            }
        }
        Ok(None)
    }
}

fn encode_i16_pcm_to_wav(samples: &[i16], sample_rate: u32, channels: u16) -> Vec<u8> {
    let ch = channels.max(1);
    let sr = sample_rate.max(1);
    let block_align = ch.saturating_mul(2);
    let byte_rate = sr.saturating_mul(u32::from(block_align));
    let data_bytes = u32::try_from(samples.len().saturating_mul(2)).unwrap_or(u32::MAX - 36);
    let max_samples = (data_bytes as usize) / 2;
    let riff_size = 36u32.saturating_add(data_bytes);

    let mut wav = Vec::with_capacity(44 + max_samples * 2);
    wav.extend_from_slice(b"RIFF");
    wav.extend_from_slice(&riff_size.to_le_bytes());
    wav.extend_from_slice(b"WAVE");
    wav.extend_from_slice(b"fmt ");
    wav.extend_from_slice(&16u32.to_le_bytes());
    wav.extend_from_slice(&1u16.to_le_bytes());
    wav.extend_from_slice(&ch.to_le_bytes());
    wav.extend_from_slice(&sr.to_le_bytes());
    wav.extend_from_slice(&byte_rate.to_le_bytes());
    wav.extend_from_slice(&block_align.to_le_bytes());
    wav.extend_from_slice(&16u16.to_le_bytes());
    wav.extend_from_slice(b"data");
    wav.extend_from_slice(&data_bytes.to_le_bytes());
    for &sample in samples.iter().take(max_samples) {
        wav.extend_from_slice(&sample.to_le_bytes());
    }
    wav
}

/// Extracts the first audio track of a video file as 16-bit PCM WAV bytes via Media Foundation.
pub fn extract_video_audio_wav(path: &Path) -> Option<Vec<u8>> {
    if !path.is_file() {
        return None;
    }
    let _com = ComGuard::init().ok()?;
    let _mf = MfSessionGuard::start().ok()?;

    let wide_url = path_to_wide_null(path);
    let reader: IMFSourceReader =
        unsafe { MFCreateSourceReaderFromURL(PCWSTR(wide_url.as_ptr()), None) }.ok()?;

    unsafe {
        let _ = reader.SetStreamSelection(MF_SOURCE_READER_ALL_STREAMS.0 as u32, false);
        reader
            .SetStreamSelection(MF_SOURCE_READER_FIRST_AUDIO_STREAM.0 as u32, true)
            .ok()?;
    }

    let (f32_samples, sample_rate, channels) = decode_mf_audio_reader_to_f32(&reader, true).ok()?;
    let pcm_i16: Vec<i16> = f32_samples
        .into_iter()
        .map(|s| (s.clamp(-1.0, 1.0) * 32_767.0).round() as i16)
        .collect();
    Some(encode_i16_pcm_to_wav(&pcm_i16, sample_rate, channels))
}

fn try_decode_qr_luma(gray: GrayImage) -> Option<String> {
    let mut prepared = rqrr::PreparedImage::prepare(gray);
    for grid in prepared.detect_grids() {
        if let Ok((_meta, content)) = grid.decode()
            && !content.is_empty()
        {
            return Some(content);
        }
    }
    None
}

/// Decodes the first QR code found in an RGBA8 pixel buffer (compositing alpha over white).
pub fn decode_qr_from_rgba(width: u32, height: u32, rgba: &[u8]) -> Option<String> {
    if width == 0 || height == 0 {
        return None;
    }
    let expected = (width as usize)
        .checked_mul(height as usize)?
        .checked_mul(4)?;
    if rgba.len() < expected {
        return None;
    }

    let mut luma_buf = Vec::with_capacity((width as usize) * (height as usize));
    for px in rgba[..expected].as_chunks::<4>().0 {
        let a = u32::from(px[3]);
        let r = (u32::from(px[0]) * a + 255 * (255 - a)) / 255;
        let g = (u32::from(px[1]) * a + 255 * (255 - a)) / 255;
        let b = (u32::from(px[2]) * a + 255 * (255 - a)) / 255;
        let y = ((r * 299 + g * 587 + b * 114) / 1000).min(255) as u8;
        luma_buf.push(y);
    }

    let gray = GrayImage::from_raw(width, height, luma_buf.clone())?;
    if let Some(decoded) = try_decode_qr_luma(gray) {
        return Some(decoded);
    }

    // Fallback for dark-mode / light-on-dark QR codes.
    let inv_buf: Vec<u8> = luma_buf.into_iter().map(|v| 255u8.saturating_sub(v)).collect();
    let inv_gray = GrayImage::from_raw(width, height, inv_buf)?;
    try_decode_qr_luma(inv_gray)
}

/// Decodes a QR code from encoded image bytes (PNG, JPEG, WebP, GIF, BMP, ICO).
pub fn decode_qr_from_image_bytes(bytes: &[u8]) -> Option<String> {
    if bytes.is_empty() {
        return None;
    }
    let rgba = image::load_from_memory(bytes).ok()?.to_rgba8();
    decode_qr_from_rgba(rgba.width(), rgba.height(), rgba.as_raw())
}

const MAX_PDF_BYTES: usize = 64 * 1024 * 1024;
const PDF_MIN_TARGET_WIDTH: u32 = 240;
const PDF_MAX_TARGET_WIDTH: u32 = 3600;
const MAX_WEBCAM_RECORD_DURATION_MS: u64 = 120_000;
const MAX_WEBCAM_RECORD_BYTES: usize = 512 * 1024 * 1024;

fn make_unique_temp_path(prefix: &str, ext: &str) -> PathBuf {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    let seq = TEMP_FILE_SEQ.fetch_add(1, Ordering::Relaxed);
    std::env::temp_dir().join(format!(
        "{prefix}_{}_{}_{}.{}",
        std::process::id(),
        nanos,
        seq,
        ext
    ))
}

struct ConditionalTempFileGuard {
    path: PathBuf,
    armed: bool,
}

impl ConditionalTempFileGuard {
    fn new(path: PathBuf) -> Self {
        Self { path, armed: true }
    }

    fn disarm(&mut self) {
        self.armed = false;
    }
}

impl Drop for ConditionalTempFileGuard {
    fn drop(&mut self) {
        if self.armed {
            let _ = std::fs::remove_file(&self.path);
        }
    }
}

#[derive(Debug, Clone)]
pub struct RenderedPdfPage {
    pub page_count: u32,
    pub page_index: u32,
    pub width: u32,
    pub height: u32,
    pub rgba: Vec<u8>,
}

/// Renders a PDF page to an unpremultiplied RGBA8 buffer via Windows `Windows.Data.Pdf`.
pub fn render_pdf_page_rgba(
    path: &Path,
    page_index: u32,
    target_width: u32,
) -> anyhow::Result<RenderedPdfPage> {
    if !path.is_file() {
        return Err(anyhow::anyhow!("Không tìm thấy tệp PDF: {}", path.display()));
    }
    let meta = std::fs::metadata(path)
        .map_err(|e| anyhow::anyhow!("Không đọc được thông tin tệp PDF: {e}"))?;
    if meta.len() == 0 {
        return Err(anyhow::anyhow!("Tệp PDF bị rỗng"));
    }
    if meta.len() > MAX_PDF_BYTES as u64 {
        return Err(anyhow::anyhow!(
            "Tệp PDF vượt quá giới hạn {} MB",
            MAX_PDF_BYTES / (1024 * 1024)
        ));
    }

    let pdf_bytes =
        std::fs::read(path).map_err(|e| anyhow::anyhow!("Không đọc được tệp PDF: {e}"))?;
    if pdf_bytes.is_empty() {
        return Err(anyhow::anyhow!("Tệp PDF bị rỗng"));
    }
    if pdf_bytes.len() > MAX_PDF_BYTES {
        return Err(anyhow::anyhow!(
            "Tệp PDF vượt quá giới hạn {} MB",
            MAX_PDF_BYTES / (1024 * 1024)
        ));
    }

    let _com = ComGuard::init().map_err(|e| anyhow::anyhow!(e))?;
    let _mta = MtaGuard::acquire().map_err(|e| anyhow::anyhow!(e))?;

    let in_stream = InMemoryRandomAccessStream::new()
        .map_err(|e| anyhow::anyhow!("Không tạo được luồng bộ nhớ PDF: {e}"))?;
    let writer = DataWriter::CreateDataWriter(&in_stream)
        .map_err(|e| anyhow::anyhow!("Không tạo được DataWriter PDF: {e}"))?;
    writer
        .WriteBytes(&pdf_bytes)
        .map_err(|e| anyhow::anyhow!("Không ghi được dữ liệu PDF vào bộ nhớ: {e}"))?;
    writer
        .StoreAsync()
        .map_err(|e| anyhow::anyhow!("Không lưu được luồng PDF: {e}"))?
        .join()
        .map_err(|e| anyhow::anyhow!("Lỗi lưu luồng PDF: {e}"))?;
    writer
        .FlushAsync()
        .map_err(|e| anyhow::anyhow!("Không xả bộ đệm luồng PDF: {e}"))?
        .join()
        .map_err(|e| anyhow::anyhow!("Lỗi xả bộ đệm luồng PDF: {e}"))?;
    let _ = writer.DetachStream();
    in_stream
        .Seek(0)
        .map_err(|e| anyhow::anyhow!("Không tua được luồng PDF về đầu: {e}"))?;

    let doc = PdfDocument::LoadFromStreamAsync(&in_stream)
        .map_err(|e| anyhow::anyhow!("Không khởi tạo được bộ đọc PDF Windows: {e}"))?
        .join()
        .map_err(|e| anyhow::anyhow!("Tệp PDF không hợp lệ hoặc cần mật khẩu: {e}"))?;

    let page_count = doc
        .PageCount()
        .map_err(|e| anyhow::anyhow!("Không đọc được số trang PDF: {e}"))?;
    if page_count == 0 {
        return Err(anyhow::anyhow!("Tệp PDF không có trang nào"));
    }
    if page_index >= page_count {
        return Err(anyhow::anyhow!(
            "Chỉ số trang PDF vượt phạm vi ({} >= {})",
            page_index,
            page_count
        ));
    }

    let page = doc
        .GetPage(page_index)
        .map_err(|e| anyhow::anyhow!("Không mở được trang PDF {}: {e}", page_index + 1))?;
    let options = PdfPageRenderOptions::new()
        .map_err(|e| anyhow::anyhow!("Không tạo được tùy chọn render PDF: {e}"))?;
    options
        .SetDestinationWidth(target_width.clamp(PDF_MIN_TARGET_WIDTH, PDF_MAX_TARGET_WIDTH))
        .map_err(|e| anyhow::anyhow!("Không đặt được chiều rộng render PDF: {e}"))?;

    let out_stream = InMemoryRandomAccessStream::new()
        .map_err(|e| anyhow::anyhow!("Không tạo được luồng ảnh đầu ra PDF: {e}"))?;
    page.RenderWithOptionsToStreamAsync(&out_stream, &options)
        .map_err(|e| anyhow::anyhow!("Không bắt đầu render trang PDF: {e}"))?
        .join()
        .map_err(|e| anyhow::anyhow!("Lỗi render trang PDF: {e}"))?;
    let _ = page.Close();

    let out_size = out_stream
        .Size()
        .map_err(|e| anyhow::anyhow!("Không đọc được kích thước ảnh PDF: {e}"))?;
    if out_size == 0 {
        return Err(anyhow::anyhow!("Trang PDF render không tạo ra dữ liệu ảnh"));
    }
    let out_len = u32::try_from(out_size)
        .ok()
        .filter(|&n| (n as usize) <= MAX_PDF_BYTES)
        .ok_or_else(|| anyhow::anyhow!("Ảnh PDF render vượt quá giới hạn kích thước"))?;

    let input_stream = out_stream
        .GetInputStreamAt(0)
        .map_err(|e| anyhow::anyhow!("Không mở được luồng đọc ảnh PDF: {e}"))?;
    let reader = DataReader::CreateDataReader(&input_stream)
        .map_err(|e| anyhow::anyhow!("Không tạo được DataReader đọc ảnh PDF: {e}"))?;
    let mut encoded_bytes = Vec::with_capacity(out_len as usize);
    let mut remaining = out_len;
    while remaining > 0 {
        let loaded = reader
            .LoadAsync(remaining)
            .map_err(|e| anyhow::anyhow!("Không nạp được dữ liệu ảnh PDF: {e}"))?
            .join()
            .map_err(|e| anyhow::anyhow!("Lỗi đọc dữ liệu ảnh PDF: {e}"))?;
        if loaded == 0 {
            break;
        }
        let mut chunk = vec![0u8; loaded as usize];
        reader
            .ReadBytes(&mut chunk)
            .map_err(|e| anyhow::anyhow!("Không sao chép được byte ảnh PDF: {e}"))?;
        encoded_bytes.extend_from_slice(&chunk);
        remaining = remaining.saturating_sub(loaded);
    }
    let _ = reader.DetachStream();

    if encoded_bytes.is_empty() {
        return Err(anyhow::anyhow!("Dữ liệu ảnh PDF đọc được bị rỗng"));
    }

    let dyn_img = image::load_from_memory(&encoded_bytes)
        .map_err(|e| anyhow::anyhow!("Không giải mã được ảnh trang PDF: {e}"))?;
    let rgba_img = dyn_img.to_rgba8();
    let (width, height) = rgba_img.dimensions();
    if width == 0 || height == 0 {
        return Err(anyhow::anyhow!("Ảnh trang PDF có kích thước bằng 0"));
    }

    Ok(RenderedPdfPage {
        page_count,
        page_index,
        width,
        height,
        rgba: rgba_img.into_raw(),
    })
}

/// Sends a local file to the Windows default shell print handler via `ShellExecuteW`.
pub fn print_file_windows(path: &Path) -> anyhow::Result<()> {
    if !path.is_file() {
        return Err(anyhow::anyhow!("Không tìm thấy tệp để in: {}", path.display()));
    }
    let _com = ComGuard::init().map_err(|e| anyhow::anyhow!(e))?;
    let wide_path = path_to_wide_null(path);
    let hinst = unsafe {
        ShellExecuteW(
            None,
            w!("print"),
            PCWSTR(wide_path.as_ptr()),
            PCWSTR::null(),
            PCWSTR::null(),
            SW_SHOWNORMAL,
        )
    };
    let code = hinst.0 as isize;
    if code <= 32 {
        return Err(anyhow::anyhow!(
            "Không thể mở trình in Windows cho tệp '{}' (mã lỗi {})",
            path.display(),
            code
        ));
    }
    Ok(())
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VideoCaptureDeviceInfo {
    pub index: usize,
    pub name: String,
    pub symbolic_link: String,
}

struct ActivateArrayGuard {
    ptr: *mut Option<IMFActivate>,
    count: u32,
}

impl Drop for ActivateArrayGuard {
    fn drop(&mut self) {
        if !self.ptr.is_null() {
            let slice = unsafe { std::slice::from_raw_parts_mut(self.ptr, self.count as usize) };
            for slot in slice {
                drop(slot.take());
            }
            unsafe { CoTaskMemFree(Some(self.ptr.cast())) };
            self.ptr = std::ptr::null_mut();
            self.count = 0;
        }
    }
}

struct MediaSourceGuard(Option<IMFMediaSource>);

impl Drop for MediaSourceGuard {
    fn drop(&mut self) {
        if let Some(source) = self.0.take() {
            let _ = unsafe { source.Shutdown() };
        }
    }
}

fn read_mf_allocated_string(attrs: &IMFAttributes, key: &GUID) -> Option<String> {
    struct CoTaskPwstrGuard(PWSTR);
    impl Drop for CoTaskPwstrGuard {
        fn drop(&mut self) {
            if !self.0.is_null() {
                unsafe { CoTaskMemFree(Some(self.0.as_ptr().cast())) };
            }
        }
    }

    let mut pwstr = PWSTR::null();
    let mut len = 0u32;
    unsafe { attrs.GetAllocatedString(key, &mut pwstr, &mut len) }.ok()?;
    if pwstr.is_null() {
        return None;
    }
    let _guard = CoTaskPwstrGuard(pwstr);
    let wide = unsafe { std::slice::from_raw_parts(pwstr.as_ptr(), len as usize) };
    let text = String::from_utf16_lossy(wide).trim().to_string();
    if text.is_empty() { None } else { Some(text) }
}

fn with_video_capture_activates<F, R>(f: F) -> anyhow::Result<R>
where
    F: FnOnce(&[Option<IMFActivate>]) -> anyhow::Result<R>,
{
    let mut attrs = None;
    unsafe { MFCreateAttributes(&mut attrs, 1) }
        .map_err(|e| anyhow::anyhow!("Không tạo được thuộc tính tìm kiếm camera: {e}"))?;
    let attrs = attrs.ok_or_else(|| anyhow::anyhow!("Thuộc tính tìm kiếm camera rỗng"))?;
    unsafe {
        attrs.SetGUID(
            &MF_DEVSOURCE_ATTRIBUTE_SOURCE_TYPE,
            &MF_DEVSOURCE_ATTRIBUTE_SOURCE_TYPE_VIDCAP_GUID,
        )
    }
    .map_err(|e| anyhow::anyhow!("Không cấu hình được bộ lọc thiết bị camera: {e}"))?;

    let mut devices_ptr: *mut Option<IMFActivate> = std::ptr::null_mut();
    let mut count = 0u32;
    let enum_res = unsafe { MFEnumDeviceSources(&attrs, &mut devices_ptr, &mut count) };
    let guard = ActivateArrayGuard {
        ptr: devices_ptr,
        count,
    };
    enum_res.map_err(|e| anyhow::anyhow!("Không liệt kê được thiết bị camera: {e}"))?;
    let slice = if guard.ptr.is_null() || guard.count == 0 {
        &[]
    } else {
        unsafe { std::slice::from_raw_parts(guard.ptr, guard.count as usize) }
    };
    let result = f(slice);
    drop(guard);
    result
}

/// Enumerates connected Windows video capture devices (webcams) via Media Foundation.
pub fn list_video_capture_devices() -> Vec<VideoCaptureDeviceInfo> {
    let Ok(_com) = ComGuard::init() else {
        return Vec::new();
    };
    let Ok(_mf) = MfSessionGuard::start() else {
        return Vec::new();
    };
    with_video_capture_activates(|activates| {
        let mut out = Vec::with_capacity(activates.len());
        for (index, slot) in activates.iter().enumerate() {
            let Some(activate) = slot.as_ref() else {
                continue;
            };
            let attrs: &IMFAttributes = activate;
            let name = read_mf_allocated_string(attrs, &MF_DEVSOURCE_ATTRIBUTE_FRIENDLY_NAME)
                .unwrap_or_else(|| format!("Camera #{}", index + 1));
            let symbolic_link = read_mf_allocated_string(
                attrs,
                &MF_DEVSOURCE_ATTRIBUTE_SOURCE_TYPE_VIDCAP_SYMBOLIC_LINK,
            )
            .unwrap_or_default();
            out.push(VideoCaptureDeviceInfo {
                index,
                name,
                symbolic_link,
            });
        }
        Ok(out)
    })
    .unwrap_or_default()
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum WebcamPixelFormat {
    Rgb32,
    Argb32,
    Nv12,
    Yuy2,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub(crate) enum YuvColorSpace {
    #[default]
    Bt601Limited,
    Bt601Full,
    Bt709Limited,
    Bt709Full,
}

fn read_mf_yuv_color_space(attrs: &IMFAttributes, height: u32) -> YuvColorSpace {
    let is_bt709 = match unsafe { attrs.GetUINT32(&MF_MT_YUV_MATRIX) } {
        Ok(m) if m == MFVideoTransferMatrix_BT709.0 as u32 => true,
        Ok(m) if m == MFVideoTransferMatrix_BT601.0 as u32 => false,
        _ => height >= 720,
    };
    let is_full = unsafe { attrs.GetUINT32(&MF_MT_VIDEO_NOMINAL_RANGE) }
        .is_ok_and(|r| r == MFNominalRange_0_255.0 as u32);
    match (is_bt709, is_full) {
        (false, false) => YuvColorSpace::Bt601Limited,
        (false, true) => YuvColorSpace::Bt601Full,
        (true, false) => YuvColorSpace::Bt709Limited,
        (true, true) => YuvColorSpace::Bt709Full,
    }
}

#[derive(Clone, Copy, Debug)]
struct WebcamStreamFormat {
    pixel_format: WebcamPixelFormat,
    width: u32,
    height: u32,
    abs_stride: usize,
    is_bottom_up: bool,
    color_space: YuvColorSpace,
}

#[inline]
fn yuv_to_rgba(y: u8, u: u8, v: u8, cs: YuvColorSpace) -> [u8; 4] {
    let d = i32::from(u) - 128;
    let e = i32::from(v) - 128;
    let (r, g, b) = match cs {
        YuvColorSpace::Bt601Limited => {
            let c = i32::from(y) - 16;
            (
                (298 * c + 409 * e + 128) >> 8,
                (298 * c - 100 * d - 208 * e + 128) >> 8,
                (298 * c + 516 * d + 128) >> 8,
            )
        }
        YuvColorSpace::Bt601Full => {
            let c = i32::from(y);
            (
                c + ((359 * e + 128) >> 8),
                c - ((88 * d + 183 * e + 128) >> 8),
                c + ((454 * d + 128) >> 8),
            )
        }
        YuvColorSpace::Bt709Limited => {
            let c = i32::from(y) - 16;
            (
                (298 * c + 459 * e + 128) >> 8,
                (298 * c - 55 * d - 136 * e + 128) >> 8,
                (298 * c + 541 * d + 128) >> 8,
            )
        }
        YuvColorSpace::Bt709Full => {
            let c = i32::from(y);
            (
                c + ((403 * e + 128) >> 8),
                c - ((48 * d + 120 * e + 128) >> 8),
                c + ((475 * d + 128) >> 8),
            )
        }
    };
    [
        r.clamp(0, 255) as u8,
        g.clamp(0, 255) as u8,
        b.clamp(0, 255) as u8,
        255,
    ]
}

#[cfg(test)]
#[inline]
fn yuv_bt601_to_rgba(y: u8, u: u8, v: u8) -> [u8; 4] {
    yuv_to_rgba(y, u, v, YuvColorSpace::Bt601Limited)
}

fn bgra_stride_to_rgba(
    raw: &[u8],
    width: u32,
    height: u32,
    abs_stride: usize,
    is_bottom_up: bool,
) -> Result<Vec<u8>, String> {
    if width == 0 || height == 0 {
        return Err("Kích thước khung hình BGRA không hợp lệ".to_string());
    }
    let w = width as usize;
    let h = height as usize;
    let row_bytes = w
        .checked_mul(4)
        .ok_or_else(|| "Chiều rộng khung hình BGRA bị tràn".to_string())?;
    if abs_stride < row_bytes {
        return Err("Stride khung hình BGRA nhỏ hơn chiều rộng".to_string());
    }
    let required = abs_stride
        .checked_mul(h - 1)
        .and_then(|v| v.checked_add(row_bytes))
        .ok_or_else(|| "Kích thước bộ đệm BGRA bị tràn".to_string())?;
    if raw.len() < required {
        return Err("Bộ đệm khung hình BGRA quá ngắn".to_string());
    }

    let mut rgba = vec![0u8; row_bytes * h];
    for y in 0..h {
        let src_y = if is_bottom_up { h - 1 - y } else { y };
        let src_row_start = src_y * abs_stride;
        let src_row = &raw[src_row_start..src_row_start + row_bytes];
        let dst_row = &mut rgba[y * row_bytes..(y + 1) * row_bytes];
        for (src_px, dst_px) in src_row
            .as_chunks::<4>()
            .0
            .iter()
            .zip(dst_row.as_chunks_mut::<4>().0)
        {
            dst_px[0] = src_px[2];
            dst_px[1] = src_px[1];
            dst_px[2] = src_px[0];
            dst_px[3] = 255;
        }
    }
    Ok(rgba)
}

pub(crate) fn infer_nv12_layout(
    buf_len: usize,
    coded_w: u32,
    coded_h: u32,
    default_abs_stride: usize,
) -> (usize, usize) {
    let w = coded_w as usize;
    let h = coded_h as usize;
    let stride = if default_abs_stride >= w
        && buf_len >= default_abs_stride.saturating_mul(h).saturating_mul(3) / 2
    {
        default_abs_stride
    } else {
        w
    };
    for align in [16usize, 32, 64] {
        let aligned_h = (h + align - 1) & !(align - 1);
        if aligned_h > h {
            let aligned_bytes = stride.saturating_mul(aligned_h).saturating_mul(3) / 2;
            if buf_len == aligned_bytes {
                return (stride, aligned_h);
            }
        }
    }
    for align in [16usize, 32, 64] {
        let aligned_h = (h + align - 1) & !(align - 1);
        if aligned_h > h {
            let aligned_bytes = stride.saturating_mul(aligned_h).saturating_mul(3) / 2;
            if (aligned_bytes..=aligned_bytes.saturating_add(4096)).contains(&buf_len) {
                return (stride, aligned_h);
            }
        }
    }
    (stride, h)
}

fn read_mf_nv12_sample(
    sample: &IMFSample,
    coded_w: u32,
    coded_h: u32,
    default_abs_stride: usize,
) -> Result<(Vec<u8>, usize, usize), String> {
    if unsafe { sample.GetBufferCount() }.unwrap_or(0) == 1
        && let Ok(buf) = unsafe { sample.GetBufferByIndex(0) }
    {
        if let Ok(buf2d2) = buf.cast::<IMF2DBuffer2>() {
            let mut scanline0: *mut u8 = std::ptr::null_mut();
            let mut pitch: i32 = 0;
            let mut buf_start: *mut u8 = std::ptr::null_mut();
            let mut buf_len: u32 = 0;
            if unsafe {
                buf2d2.Lock2DSize(
                    MF2DBuffer_LockFlags_Read,
                    &mut scanline0,
                    &mut pitch,
                    &mut buf_start,
                    &mut buf_len,
                )
            }
            .is_ok()
            {
                let _guard = MediaBuffer2DLockGuard { buf: &buf2d2 };
                if pitch > 0 && !scanline0.is_null() && !buf_start.is_null() && buf_len > 0 {
                    let start_addr = buf_start as usize;
                    let scan_addr = scanline0 as usize;
                    let total_len = buf_len as usize;
                    if scan_addr >= start_addr && scan_addr < start_addr.saturating_add(total_len) {
                        let avail_len = total_len - (scan_addr - start_addr);
                        let abs_pitch = pitch.unsigned_abs() as usize;
                        let min_needed = abs_pitch
                            .saturating_mul(coded_h as usize)
                            .saturating_mul(3)
                            / 2;
                        if abs_pitch >= coded_w as usize && avail_len >= min_needed {
                            let copied =
                                unsafe { std::slice::from_raw_parts(scanline0, avail_len) }
                                    .to_vec();
                            let (stride, y_plane_height) =
                                infer_nv12_layout(copied.len(), coded_w, coded_h, abs_pitch);
                            return Ok((copied, stride, y_plane_height));
                        }
                    }
                }
            }
        }

        if let Ok(buf2d) = buf.cast::<IMF2DBuffer>() {
            let min_needed = (coded_w as usize)
                .saturating_mul(coded_h as usize)
                .saturating_mul(3)
                / 2;
            if let Ok(contig_len) = unsafe { buf2d.GetContiguousLength() }
                && (contig_len as usize) >= min_needed
            {
                let mut copied = vec![0u8; contig_len as usize];
                if unsafe { buf2d.ContiguousCopyTo(&mut copied) }.is_ok() {
                    let (stride, y_plane_height) =
                        infer_nv12_layout(copied.len(), coded_w, coded_h, coded_w as usize);
                    return Ok((copied, stride, y_plane_height));
                }
            }
        }
    }

    let buffer = unsafe { sample.ConvertToContiguousBuffer() }
        .map_err(|e| format!("Không chuyển đổi được bộ đệm NV12: {e}"))?;
    let mut ptr: *mut u8 = std::ptr::null_mut();
    let mut cur_len = 0u32;
    unsafe { buffer.Lock(&mut ptr, None, Some(&mut cur_len)) }
        .map_err(|e| format!("Không khóa được bộ đệm NV12: {e}"))?;
    let _lock_guard = MediaBufferLockGuard { buf: &buffer };
    if ptr.is_null() || cur_len == 0 {
        return Ok((Vec::new(), coded_w as usize, coded_h as usize));
    }
    let copied = unsafe { std::slice::from_raw_parts(ptr, cur_len as usize) }.to_vec();
    let (stride, y_plane_height) =
        infer_nv12_layout(copied.len(), coded_w, coded_h, default_abs_stride);
    Ok((copied, stride, y_plane_height))
}

pub use super::{fit_voip_encode_dimensions, rotate_rgba, scale_nv12_bilinear};

fn nv12_to_rgba(
    raw: &[u8],
    width: u32,
    height: u32,
    stride: usize,
    color_space: YuvColorSpace,
) -> Result<Vec<u8>, String> {
    nv12_to_rgba_with_layout(raw, width, height, stride, height as usize, color_space)
}

#[cfg(test)]
pub(crate) fn nv12_to_rgba_with_plane_height(
    raw: &[u8],
    width: u32,
    height: u32,
    stride: usize,
    y_plane_height: usize,
) -> Result<Vec<u8>, String> {
    nv12_to_rgba_with_layout(
        raw,
        width,
        height,
        stride,
        y_plane_height,
        YuvColorSpace::Bt601Limited,
    )
}

pub(crate) fn nv12_to_rgba_with_layout(
    raw: &[u8],
    width: u32,
    height: u32,
    stride: usize,
    y_plane_height: usize,
    color_space: YuvColorSpace,
) -> Result<Vec<u8>, String> {
    if width == 0 || height == 0 {
        return Err("Kích thước khung hình NV12 không hợp lệ".to_string());
    }
    let w = width as usize;
    let h = height as usize;
    if y_plane_height < h {
        return Err("Chiều cao mặt phẳng Y NV12 nhỏ hơn chiều cao khung hình".to_string());
    }
    let min_uv_row_bytes = w
        .div_ceil(2)
        .checked_mul(2)
        .ok_or_else(|| "Chiều rộng khung hình NV12 bị tràn".to_string())?;
    if stride < w || stride < min_uv_row_bytes {
        return Err("Stride khung hình NV12 nhỏ hơn yêu cầu".to_string());
    }
    let y_plane_bytes = stride
        .checked_mul(y_plane_height)
        .ok_or_else(|| "Kích thước mặt phẳng Y NV12 bị tràn".to_string())?;
    let uv_rows = h.div_ceil(2);
    let required = y_plane_bytes
        .checked_add(stride.saturating_mul(uv_rows - 1))
        .and_then(|v| v.checked_add(min_uv_row_bytes))
        .ok_or_else(|| "Kích thước bộ đệm NV12 bị tràn".to_string())?;
    if raw.len() < required {
        return Err("Bộ đệm khung hình NV12 quá ngắn".to_string());
    }

    let out_len = w
        .checked_mul(h)
        .and_then(|px| px.checked_mul(4))
        .ok_or_else(|| "Kích thước ảnh RGBA đầu ra NV12 bị tràn".to_string())?;
    let mut rgba = vec![0u8; out_len];
    for y in 0..h {
        let y_row_start = y * stride;
        let uv_row_start = y_plane_bytes + (y / 2) * stride;
        let dst_row = &mut rgba[y * w * 4..(y + 1) * w * 4];
        for x in 0..w {
            let y_val = raw[y_row_start + x];
            let uv_idx = uv_row_start + (x & !1);
            let u_val = raw[uv_idx];
            let v_val = raw[uv_idx + 1];
            dst_row[x * 4..x * 4 + 4].copy_from_slice(&yuv_to_rgba(y_val, u_val, v_val, color_space));
        }
    }
    Ok(rgba)
}

fn yuy2_to_rgba(
    raw: &[u8],
    width: u32,
    height: u32,
    stride: usize,
    color_space: YuvColorSpace,
) -> Result<Vec<u8>, String> {
    if width == 0 || height == 0 {
        return Err("Kích thước khung hình YUY2 không hợp lệ".to_string());
    }
    let w = width as usize;
    let h = height as usize;
    let min_row_bytes = w
        .div_ceil(2)
        .checked_mul(4)
        .ok_or_else(|| "Chiều rộng khung hình YUY2 bị tràn".to_string())?;
    if stride < min_row_bytes {
        return Err("Stride khung hình YUY2 nhỏ hơn yêu cầu".to_string());
    }
    let required = stride
        .checked_mul(h - 1)
        .and_then(|v| v.checked_add(min_row_bytes))
        .ok_or_else(|| "Kích thước bộ đệm YUY2 bị tràn".to_string())?;
    if raw.len() < required {
        return Err("Bộ đệm khung hình YUY2 quá ngắn".to_string());
    }

    let out_len = w
        .checked_mul(h)
        .and_then(|px| px.checked_mul(4))
        .ok_or_else(|| "Kích thước ảnh RGBA đầu ra YUY2 bị tràn".to_string())?;
    let mut rgba = vec![0u8; out_len];
    for y in 0..h {
        let row_start = y * stride;
        let dst_row = &mut rgba[y * w * 4..(y + 1) * w * 4];
        let mut x = 0usize;
        while x < w {
            let pair = row_start + (x / 2) * 4;
            let y0 = raw[pair];
            let u = raw[pair + 1];
            let y1 = raw[pair + 2];
            let v = raw[pair + 3];
            dst_row[x * 4..x * 4 + 4].copy_from_slice(&yuv_to_rgba(y0, u, v, color_space));
            if x + 1 < w {
                dst_row[(x + 1) * 4..(x + 1) * 4 + 4]
                    .copy_from_slice(&yuv_to_rgba(y1, u, v, color_space));
            }
            x += 2;
        }
    }
    Ok(rgba)
}

fn rgba_to_nv12(rgba: &[u8], width: u32, height: u32) -> Result<Vec<u8>, String> {
    if width < 2 || height < 2 || !width.is_multiple_of(2) || !height.is_multiple_of(2) {
        return Err("Kích thước NV12 phải là số chẵn >= 2".to_string());
    }
    let w = width as usize;
    let h = height as usize;
    let expected_rgba = w
        .checked_mul(h)
        .and_then(|px| px.checked_mul(4))
        .ok_or_else(|| "Kích thước bộ đệm RGBA bị tràn".to_string())?;
    if rgba.len() < expected_rgba {
        return Err("Bộ đệm RGBA quá ngắn để chuyển sang NV12".to_string());
    }

    let y_len = w * h;
    let uv_len = y_len / 2;
    let mut nv12 = vec![0u8; y_len + uv_len];
    let (y_plane, uv_plane) = nv12.split_at_mut(y_len);

    for row in 0..h {
        let src_row = &rgba[row * w * 4..(row + 1) * w * 4];
        let y_row = &mut y_plane[row * w..(row + 1) * w];
        for (px, dst_y) in src_row.as_chunks::<4>().0.iter().zip(y_row.iter_mut()) {
            let r = i32::from(px[0]);
            let g = i32::from(px[1]);
            let b = i32::from(px[2]);
            *dst_y = (((66 * r + 129 * g + 25 * b + 128) >> 8) + 16).clamp(16, 235) as u8;
        }
    }

    for by in 0..(h / 2) {
        let r0 = by * 2;
        let r1 = r0 + 1;
        let uv_row = &mut uv_plane[by * w..(by + 1) * w];
        for bx in 0..(w / 2) {
            let c0 = bx * 2;
            let i00 = (r0 * w + c0) * 4;
            let i01 = i00 + 4;
            let i10 = (r1 * w + c0) * 4;
            let i11 = i10 + 4;
            let r_avg = (i32::from(rgba[i00])
                + i32::from(rgba[i01])
                + i32::from(rgba[i10])
                + i32::from(rgba[i11])
                + 2)
                >> 2;
            let g_avg = (i32::from(rgba[i00 + 1])
                + i32::from(rgba[i01 + 1])
                + i32::from(rgba[i10 + 1])
                + i32::from(rgba[i11 + 1])
                + 2)
                >> 2;
            let b_avg = (i32::from(rgba[i00 + 2])
                + i32::from(rgba[i01 + 2])
                + i32::from(rgba[i10 + 2])
                + i32::from(rgba[i11 + 2])
                + 2)
                >> 2;
            uv_row[bx * 2] =
                (((-38 * r_avg - 74 * g_avg + 112 * b_avg + 128) >> 8) + 128).clamp(16, 240) as u8;
            uv_row[bx * 2 + 1] =
                (((112 * r_avg - 94 * g_avg - 18 * b_avg + 128) >> 8) + 128).clamp(16, 240) as u8;
        }
    }
    Ok(nv12)
}

fn crop_rgba_even(rgba: &[u8], width: u32, height: u32) -> Result<(u32, u32, Vec<u8>), String> {
    let even_w = width & !1;
    let even_h = height & !1;
    if even_w < 2 || even_h < 2 {
        return Err("Độ phân giải camera quá nhỏ để ghi video".to_string());
    }
    if even_w == width && even_h == height {
        return Ok((even_w, even_h, rgba.to_vec()));
    }
    let src_stride = (width as usize) * 4;
    let dst_stride = (even_w as usize) * 4;
    let mut out = Vec::with_capacity(dst_stride * (even_h as usize));
    for row in 0..(even_h as usize) {
        let start = row * src_stride;
        out.extend_from_slice(&rgba[start..start + dst_stride]);
    }
    Ok((even_w, even_h, out))
}

fn subtype_to_webcam_pixel_format(subtype: &GUID) -> Option<WebcamPixelFormat> {
    if *subtype == MFVideoFormat_RGB32 {
        Some(WebcamPixelFormat::Rgb32)
    } else if *subtype == MFVideoFormat_ARGB32 {
        Some(WebcamPixelFormat::Argb32)
    } else if *subtype == MFVideoFormat_NV12 {
        Some(WebcamPixelFormat::Nv12)
    } else if *subtype == MFVideoFormat_YUY2 {
        Some(WebcamPixelFormat::Yuy2)
    } else {
        None
    }
}

fn read_webcam_stream_format(reader: &IMFSourceReader) -> Result<WebcamStreamFormat, String> {
    let cur_type =
        unsafe { reader.GetCurrentMediaType(MF_SOURCE_READER_FIRST_VIDEO_STREAM.0 as u32) }
            .map_err(|e| format!("Không đọc được định dạng camera hiện tại: {e}"))?;
    let attrs: &IMFAttributes = (&cur_type).into();
    let subtype = unsafe { attrs.GetGUID(&MF_MT_SUBTYPE) }
        .map_err(|e| format!("Không đọc được mã định dạng điểm ảnh camera: {e}"))?;
    let pixel_format = subtype_to_webcam_pixel_format(&subtype)
        .ok_or_else(|| "Định dạng điểm ảnh camera không được hỗ trợ".to_string())?;

    let packed_size = unsafe { attrs.GetUINT64(&MF_MT_FRAME_SIZE) }
        .map_err(|e| format!("Không đọc được độ phân giải camera: {e}"))?;
    let width = (packed_size >> 32) as u32;
    let height = (packed_size & 0xFFFF_FFFF) as u32;
    if width == 0 || height == 0 {
        return Err("Độ phân giải camera trả về bằng 0".to_string());
    }

    let min_stride = match pixel_format {
        WebcamPixelFormat::Rgb32 | WebcamPixelFormat::Argb32 => (width as usize) * 4,
        WebcamPixelFormat::Nv12 => (width as usize).div_ceil(2) * 2,
        WebcamPixelFormat::Yuy2 => (width as usize).div_ceil(2) * 4,
    };
    let default_stride = unsafe { attrs.GetUINT32(&MF_MT_DEFAULT_STRIDE) }
        .map(|v| v as i32)
        .unwrap_or(min_stride as i32);
    let abs_stride = (default_stride.unsigned_abs() as usize).max(min_stride);
    let is_bottom_up = matches!(
        pixel_format,
        WebcamPixelFormat::Rgb32 | WebcamPixelFormat::Argb32
    ) && default_stride < 0;
    let color_space = read_mf_yuv_color_space(attrs, height);

    Ok(WebcamStreamFormat {
        pixel_format,
        width,
        height,
        abs_stride,
        is_bottom_up,
        color_space,
    })
}

fn negotiate_webcam_stream_format(
    reader: &IMFSourceReader,
    prefer_nv12: bool,
) -> Result<WebcamStreamFormat, String> {
    let preferred_subtypes = if prefer_nv12 {
        [
            MFVideoFormat_NV12,
            MFVideoFormat_YUY2,
            MFVideoFormat_RGB32,
            MFVideoFormat_ARGB32,
        ]
    } else {
        [
            MFVideoFormat_RGB32,
            MFVideoFormat_ARGB32,
            MFVideoFormat_NV12,
            MFVideoFormat_YUY2,
        ]
    };
    let mut configured = false;
    for subtype in preferred_subtypes {
        if let Ok(target_type) = unsafe { MFCreateMediaType() } {
            let attrs: &IMFAttributes = (&target_type).into();
            let set_ok = unsafe {
                attrs
                    .SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Video)
                    .and_then(|()| attrs.SetGUID(&MF_MT_SUBTYPE, &subtype))
                    .and_then(|()| {
                        reader.SetCurrentMediaType(
                            MF_SOURCE_READER_FIRST_VIDEO_STREAM.0 as u32,
                            None,
                            &target_type,
                        )
                    })
            };
            if set_ok.is_ok() {
                configured = true;
                break;
            }
        }
    }

    if !configured {
        for idx in 0..64u32 {
            let Ok(native_type) =
                (unsafe { reader.GetNativeMediaType(MF_SOURCE_READER_FIRST_VIDEO_STREAM.0 as u32, idx) })
            else {
                break;
            };
            let attrs: &IMFAttributes = (&native_type).into();
            let Ok(subtype) = (unsafe { attrs.GetGUID(&MF_MT_SUBTYPE) }) else {
                continue;
            };
            if subtype_to_webcam_pixel_format(&subtype).is_some()
                && unsafe {
                    reader.SetCurrentMediaType(
                        MF_SOURCE_READER_FIRST_VIDEO_STREAM.0 as u32,
                        None,
                        &native_type,
                    )
                }
                .is_ok()
            {
                configured = true;
                break;
            }
        }
    }

    if !configured {
        return Err("Camera không hỗ trợ định dạng RGB32, ARGB32, NV12 hoặc YUY2".to_string());
    }
    read_webcam_stream_format(reader)
}

fn voip_webcam_candidate_rank(
    width: u32,
    height: u32,
    fps: f64,
    target_w: u32,
    target_h: u32,
    format_rank: u8,
) -> (u8, u8, i64, u8, i64) {
    let low_fps_penalty = u8::from(fps < 14.5);
    let undersize_penalty = u8::from(width < target_w || height < target_h);
    let size_diff = (i64::from(width) - i64::from(target_w)).abs()
        + (i64::from(height) - i64::from(target_h)).abs();
    let fps_neg = -((fps.min(120.0) * 100.0) as i64);
    (low_fps_penalty, undersize_penalty, size_diff, format_rank, fps_neg)
}

fn negotiate_voip_webcam_stream_format(
    reader: &IMFSourceReader,
    target_w: u32,
    target_h: u32,
) -> Result<WebcamStreamFormat, String> {
    struct NativeCandidate {
        native_type: IMFMediaType,
        subtype: GUID,
        width: u32,
        height: u32,
        packed_fps: Option<u64>,
        rank: (u8, u8, i64, u8, i64),
    }

    let mut candidates = Vec::new();
    for idx in 0..128u32 {
        let Ok(native_type) =
            (unsafe { reader.GetNativeMediaType(MF_SOURCE_READER_FIRST_VIDEO_STREAM.0 as u32, idx) })
        else {
            break;
        };
        let attrs: &IMFAttributes = (&native_type).into();
        let Ok(subtype) = (unsafe { attrs.GetGUID(&MF_MT_SUBTYPE) }) else {
            continue;
        };
        let Ok(packed_size) = (unsafe { attrs.GetUINT64(&MF_MT_FRAME_SIZE) }) else {
            continue;
        };
        let width = (packed_size >> 32) as u32;
        let height = (packed_size & 0xFFFF_FFFF) as u32;
        if width < 2 || height < 2 {
            continue;
        }
        let packed_fps = unsafe { attrs.GetUINT64(&MF_MT_FRAME_RATE) }.ok();
        let fps = packed_fps
            .map(|p| {
                let num = (p >> 32) as u32;
                let den = (p & 0xFFFF_FFFF) as u32;
                if den > 0 {
                    f64::from(num) / f64::from(den)
                } else {
                    0.0
                }
            })
            .unwrap_or(30.0);
        let format_rank = if subtype == MFVideoFormat_NV12 {
            0
        } else if subtype == MFVideoFormat_YUY2 {
            1
        } else if subtype == MFVideoFormat_RGB32 || subtype == MFVideoFormat_ARGB32 {
            2
        } else {
            3
        };
        let rank = voip_webcam_candidate_rank(width, height, fps, target_w, target_h, format_rank);

        candidates.push(NativeCandidate {
            native_type,
            subtype,
            width,
            height,
            packed_fps,
            rank,
        });
    }

    candidates.sort_by_key(|c| c.rank);

    for cand in &candidates {
        if let Ok(nv12_type) = unsafe { MFCreateMediaType() } {
            let attrs: &IMFAttributes = (&nv12_type).into();
            let set_res = unsafe {
                attrs
                    .SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Video)
                    .and_then(|()| attrs.SetGUID(&MF_MT_SUBTYPE, &MFVideoFormat_NV12))
                    .and_then(|()| {
                        attrs.SetUINT64(
                            &MF_MT_FRAME_SIZE,
                            pack_u32_pair(cand.width, cand.height),
                        )
                    })
                    .and_then(|()| {
                        if let Some(fps_val) = cand.packed_fps {
                            attrs.SetUINT64(&MF_MT_FRAME_RATE, fps_val)
                        } else {
                            Ok(())
                        }
                    })
                    .and_then(|()| {
                        reader.SetCurrentMediaType(
                            MF_SOURCE_READER_FIRST_VIDEO_STREAM.0 as u32,
                            None,
                            &nv12_type,
                        )
                    })
            };
            if set_res.is_ok()
                && let Ok(fmt) = read_webcam_stream_format(reader)
            {
                return Ok(fmt);
            }
        }

        if subtype_to_webcam_pixel_format(&cand.subtype).is_some()
            && unsafe {
                reader.SetCurrentMediaType(
                    MF_SOURCE_READER_FIRST_VIDEO_STREAM.0 as u32,
                    None,
                    &cand.native_type,
                )
            }
            .is_ok()
            && let Ok(fmt) = read_webcam_stream_format(reader)
        {
            return Ok(fmt);
        }
    }

    negotiate_webcam_stream_format(reader, true)
}

#[cfg(test)]
fn extract_packed_nv12_even(
    raw: &[u8],
    width: u32,
    height: u32,
    stride: usize,
) -> Result<(u32, u32, Vec<u8>), String> {
    extract_packed_nv12_even_with_plane_height(raw, width, height, stride, height as usize)
}

fn extract_packed_nv12_even_with_plane_height(
    raw: &[u8],
    width: u32,
    height: u32,
    stride: usize,
    y_plane_height: usize,
) -> Result<(u32, u32, Vec<u8>), String> {
    let even_w = (width & !1) as usize;
    let even_h = (height & !1) as usize;
    if even_w < 2 || even_h < 2 {
        return Err("Độ phân giải camera quá nhỏ để xử lý NV12".to_string());
    }
    let w = width as usize;
    let h = height as usize;
    if y_plane_height < h {
        return Err("Chiều cao mặt phẳng Y NV12 nhỏ hơn chiều cao khung hình".to_string());
    }
    let min_uv_row_bytes = w.div_ceil(2) * 2;
    if stride < w || stride < min_uv_row_bytes {
        return Err("Stride khung hình NV12 nhỏ hơn yêu cầu".to_string());
    }
    let y_plane_bytes = stride
        .checked_mul(y_plane_height)
        .ok_or_else(|| "Kích thước mặt phẳng Y NV12 bị tràn".to_string())?;
    let uv_rows = h.div_ceil(2);
    let required = y_plane_bytes
        .checked_add(stride.saturating_mul(uv_rows.saturating_sub(1)))
        .and_then(|v| v.checked_add(min_uv_row_bytes))
        .ok_or_else(|| "Kích thước bộ đệm NV12 bị tràn".to_string())?;
    if raw.len() < required {
        return Err("Bộ đệm khung hình NV12 quá ngắn".to_string());
    }

    let out_y_bytes = even_w * even_h;
    let out_uv_rows = even_h / 2;
    let out_len = out_y_bytes + out_uv_rows * even_w;
    if stride == even_w && h == even_h && y_plane_height == even_h {
        return Ok((even_w as u32, even_h as u32, raw[..out_len].to_vec()));
    }

    let mut out = Vec::with_capacity(out_len);
    for row in 0..even_h {
        let start = row * stride;
        out.extend_from_slice(&raw[start..start + even_w]);
    }
    for row in 0..out_uv_rows {
        let start = y_plane_bytes + row * stride;
        out.extend_from_slice(&raw[start..start + even_w]);
    }
    Ok((even_w as u32, even_h as u32, out))
}

fn decode_webcam_buffer_to_rgba(raw: &[u8], fmt: WebcamStreamFormat) -> Result<Vec<u8>, String> {
    match fmt.pixel_format {
        WebcamPixelFormat::Rgb32 | WebcamPixelFormat::Argb32 => {
            bgra_stride_to_rgba(raw, fmt.width, fmt.height, fmt.abs_stride, fmt.is_bottom_up)
        }
        WebcamPixelFormat::Nv12 => {
            nv12_to_rgba(raw, fmt.width, fmt.height, fmt.abs_stride, fmt.color_space)
        }
        WebcamPixelFormat::Yuy2 => {
            yuy2_to_rgba(raw, fmt.width, fmt.height, fmt.abs_stride, fmt.color_space)
        }
    }
}

struct RecordedNv12Frame {
    timestamp_ms: u64,
    width: u32,
    height: u32,
    nv12: Vec<u8>,
}

type WebcamFrameSlot = Arc<Mutex<Option<(u32, u32, Vec<u8>)>>>;

#[derive(Default)]
struct WebcamRecordingState {
    active: bool,
    started_at: Option<Instant>,
    total_bytes: usize,
    frames: Vec<RecordedNv12Frame>,
    audio_recorder: Option<VoiceRecorder>,
    completed_pcm_44k: Option<Vec<i16>>,
}

impl WebcamRecordingState {
    fn append_frame_or_check_cap(
        &mut self,
        elapsed_ms: u64,
        width: u32,
        height: u32,
        nv12: Vec<u8>,
    ) -> Result<(), Option<VoiceRecorder>> {
        if !self.active {
            return Ok(());
        }
        if elapsed_ms > MAX_WEBCAM_RECORD_DURATION_MS
            || self.total_bytes.saturating_add(nv12.len()) > MAX_WEBCAM_RECORD_BYTES
        {
            return Err(self.audio_recorder.take());
        }
        self.total_bytes += nv12.len();
        self.frames.push(RecordedNv12Frame {
            timestamp_ms: elapsed_ms,
            width,
            height,
            nv12,
        });
        Ok(())
    }
}

/// Live Windows Media Foundation webcam preview & H.264/AAC MP4 recording session.
pub struct WebcamCaptureSession {
    latest_frame: WebcamFrameSlot,
    recording: Arc<Mutex<WebcamRecordingState>>,
    recording_active: Arc<AtomicBool>,
    stopped: Arc<AtomicBool>,
    disconnected: Arc<AtomicBool>,
    stream_error: Arc<Mutex<Option<String>>>,
    cap_reached: Arc<AtomicBool>,
    worker: Mutex<Option<JoinHandle<()>>>,
}

fn resolve_webcam_device_index(device_name: Option<&str>) -> usize {
    let Some(target) = device_name.map(str::trim).filter(|s| !s.is_empty()) else {
        return 0;
    };
    let devices = list_video_capture_devices();
    if let Some(dev) = devices
        .iter()
        .find(|d| d.name.eq_ignore_ascii_case(target) || d.symbolic_link.eq_ignore_ascii_case(target))
    {
        return dev.index;
    }
    let lower = target.to_ascii_lowercase();
    if let Some(dev) = devices
        .iter()
        .find(|d| d.name.to_ascii_lowercase().contains(&lower))
    {
        return dev.index;
    }
    0
}

impl WebcamCaptureSession {
    /// Opens the webcam at `device_index` and starts capturing live RGBA preview frames.
    pub fn start(device_index: usize) -> anyhow::Result<Self> {
        Self::start_inner(device_index, None, None)
    }

    /// Opens the named (or default) webcam and streams even-cropped NV12 frames for VoIP encoding
    /// while also updating `latest_frame` RGBA for local PiP preview.
    pub fn start_for_voip(
        device_name: Option<&str>,
        target_w: u32,
        target_h: u32,
        nv12_tx: std::sync::mpsc::SyncSender<(u32, u32, Vec<u8>)>,
    ) -> anyhow::Result<Self> {
        let device_index = resolve_webcam_device_index(device_name);
        let safe_w = target_w.max(2) & !1;
        let safe_h = target_h.max(2) & !1;
        Self::start_inner(device_index, Some((safe_w, safe_h)), Some(nv12_tx))
    }

    fn start_inner(
        device_index: usize,
        voip_target: Option<(u32, u32)>,
        voip_nv12_tx: Option<std::sync::mpsc::SyncSender<(u32, u32, Vec<u8>)>>,
    ) -> anyhow::Result<Self> {
        let latest_frame = Arc::new(Mutex::new(None));
        let recording = Arc::new(Mutex::new(WebcamRecordingState::default()));
        let recording_active = Arc::new(AtomicBool::new(false));
        let stopped = Arc::new(AtomicBool::new(false));
        let disconnected = Arc::new(AtomicBool::new(false));
        let stream_error = Arc::new(Mutex::new(None));
        let cap_reached = Arc::new(AtomicBool::new(false));

        let w_latest = Arc::clone(&latest_frame);
        let w_rec = Arc::clone(&recording);
        let w_rec_active = Arc::clone(&recording_active);
        let w_stopped = Arc::clone(&stopped);
        let w_disconnected = Arc::clone(&disconnected);
        let w_stream_error = Arc::clone(&stream_error);
        let w_cap_reached = Arc::clone(&cap_reached);
        let (init_tx, init_rx) = mpsc::sync_channel::<anyhow::Result<()>>(1);

        let worker = thread::Builder::new()
            .name("zalo-webcam-cap".to_string())
            .spawn(move || {
                run_webcam_capture_loop(
                    device_index,
                    voip_target,
                    voip_nv12_tx,
                    w_latest,
                    w_rec,
                    w_rec_active,
                    w_stopped,
                    w_disconnected,
                    w_stream_error,
                    w_cap_reached,
                    init_tx,
                );
            })
            .map_err(|e| anyhow::anyhow!("Không khởi tạo được luồng camera: {e}"))?;

        match init_rx.recv() {
            Ok(Ok(())) => Ok(Self {
                latest_frame,
                recording,
                recording_active,
                stopped,
                disconnected,
                stream_error,
                cap_reached,
                worker: Mutex::new(Some(worker)),
            }),
            Ok(Err(err)) => {
                stopped.store(true, Ordering::Release);
                let _ = worker.join();
                Err(err)
            }
            Err(_) => {
                stopped.store(true, Ordering::Release);
                let _ = worker.join();
                Err(anyhow::anyhow!("Luồng camera dừng đột ngột khi khởi động"))
            }
        }
    }

    /// Returns the most recently captured `(width, height, rgba)` camera preview frame.
    pub fn latest_frame(&self) -> Option<(u32, u32, Vec<u8>)> {
        self.latest_frame.lock().ok().and_then(|g| g.clone())
    }

    /// Returns and clears the latest camera stream error, if any.
    pub fn take_stream_error(&self) -> Option<String> {
        self.stream_error.lock().ok().and_then(|mut g| g.take())
    }

    /// Returns `true` when the camera capture loop ended due to disconnect or stream failure.
    pub fn is_disconnected(&self) -> bool {
        self.disconnected.load(Ordering::Acquire)
    }

    /// Returns `true` once if recording hit the maximum duration or size limit.
    pub fn take_recording_cap_reached(&self) -> bool {
        self.cap_reached.swap(false, Ordering::AcqRel)
    }

    /// Starts buffering captured frames and best-effort microphone audio for H.264/AAC MP4 encoding.
    pub fn start_recording(&self, mic_device_id: Option<u32>) -> anyhow::Result<()> {
        self.start_recording_with_dsp(mic_device_id, VoiceDspConfig::default())
    }

    /// Starts buffering captured frames and microphone audio with configurable voice DSP.
    pub fn start_recording_with_dsp(
        &self,
        mic_device_id: Option<u32>,
        dsp: VoiceDspConfig,
    ) -> anyhow::Result<()> {
        if self.stopped.load(Ordering::Acquire) {
            return Err(anyhow::anyhow!("Phiên camera đã dừng"));
        }
        if self.disconnected.load(Ordering::Acquire) {
            return Err(anyhow::anyhow!("Camera đã ngắt kết nối"));
        }
        {
            let mut rec = self
                .recording
                .lock()
                .map_err(|_| anyhow::anyhow!("Không truy cập được trạng thái quay video"))?;
            if rec.active {
                return Err(anyhow::anyhow!("Đang trong quá trình quay video"));
            }
            rec.active = true;
            rec.started_at = Some(Instant::now());
            rec.total_bytes = 0;
            rec.frames.clear();
            rec.audio_recorder = None;
            rec.completed_pcm_44k = None;
        }
        self.cap_reached.store(false, Ordering::Release);

        let audio_recorder = VoiceRecorder::start_with_options(mic_device_id, dsp, None).ok();
        if let Ok(mut rec) = self.recording.lock()
            && rec.active
        {
            rec.audio_recorder = audio_recorder;
        }
        self.recording_active.store(true, Ordering::Release);
        Ok(())
    }

    /// Returns `true` when video recording is currently active.
    pub fn is_recording(&self) -> bool {
        self.recording_active.load(Ordering::Acquire)
    }

    /// Returns elapsed recording time in milliseconds, or `0` when not recording.
    pub fn recording_elapsed_ms(&self) -> u64 {
        let Ok(rec) = self.recording.lock() else {
            return 0;
        };
        if !rec.active {
            return 0;
        }
        rec.started_at
            .map_or(0, |t| u64::try_from(t.elapsed().as_millis()).unwrap_or(u64::MAX))
            .min(MAX_WEBCAM_RECORD_DURATION_MS)
    }

    /// Stops active video recording and writes an H.264 MP4 file (with AAC audio if captured) in the temp directory.
    pub fn stop_recording_mp4(&self) -> anyhow::Result<PathBuf> {
        self.recording_active.store(false, Ordering::Release);
        self.cap_reached.store(false, Ordering::Release);
        let (frames, audio_recorder, completed_pcm_44k) = {
            let mut rec = self
                .recording
                .lock()
                .map_err(|_| anyhow::anyhow!("Không truy cập được bộ đệm quay video"))?;
            if !rec.active {
                return Err(anyhow::anyhow!("Chưa bắt đầu quay video"));
            }
            rec.active = false;
            rec.started_at = None;
            rec.total_bytes = 0;
            (
                std::mem::take(&mut rec.frames),
                rec.audio_recorder.take(),
                rec.completed_pcm_44k.take(),
            )
        };
        let pcm_44k = completed_pcm_44k.unwrap_or_else(|| {
            audio_recorder
                .and_then(|rec| rec.stop_raw_pcm().ok())
                .map(|(sample_rate, pcm)| {
                    resample_pcm_linear(&pcm, sample_rate, AAC_TARGET_SAMPLE_RATE)
                })
                .unwrap_or_default()
        });

        if frames.is_empty() {
            return Err(anyhow::anyhow!("Chưa ghi được khung hình video nào"));
        }
        encode_nv12_frames_to_h264_mp4(&frames, &pcm_44k)
    }

    /// Encodes the latest captured camera frame as a temporary PNG file and returns its path.
    pub fn capture_photo_png(&self) -> anyhow::Result<PathBuf> {
        let (width, height, rgba) = self
            .latest_frame()
            .ok_or_else(|| anyhow::anyhow!("Chưa có khung hình nào từ camera để chụp ảnh"))?;
        let png_bytes =
            encode_rgba_to_png(&rgba, width, height).map_err(|e| anyhow::anyhow!(e))?;
        let out_path = make_unique_temp_path("zalorust_cam_photo", "png");
        let mut guard = ConditionalTempFileGuard::new(out_path.clone());
        std::fs::write(&out_path, &png_bytes)
            .map_err(|e| anyhow::anyhow!("Không lưu được ảnh chụp camera: {e}"))?;
        guard.disarm();
        Ok(out_path)
    }

    /// Signals the background capture thread to exit and waits for camera cleanup.
    pub fn stop(&self) {
        self.recording_active.store(false, Ordering::Release);
        self.stopped.store(true, Ordering::Release);
        if let Ok(mut rec) = self.recording.lock() {
            rec.active = false;
            rec.completed_pcm_44k = None;
            let _ = rec.audio_recorder.take();
        }
        if let Ok(mut guard) = self.worker.lock()
            && let Some(handle) = guard.take()
        {
            let _ = handle.join();
        }
    }
}

impl Drop for WebcamCaptureSession {
    fn drop(&mut self) {
        self.stop();
    }
}

fn finish_webcam_audio_recorder(
    recording: &Mutex<WebcamRecordingState>,
    recording_active: &AtomicBool,
    pre_taken: Option<VoiceRecorder>,
) {
    recording_active.store(false, Ordering::Release);
    let audio_rec = pre_taken
        .or_else(|| recording.lock().ok().and_then(|mut rec| rec.audio_recorder.take()));
    if let Some(rec) = audio_rec
        && let Ok((sample_rate, pcm)) = rec.stop_raw_pcm()
    {
        let pcm_44k = resample_pcm_linear(&pcm, sample_rate, AAC_TARGET_SAMPLE_RATE);
        if let Ok(mut state) = recording.lock()
            && state.active
        {
            state.completed_pcm_44k = Some(pcm_44k);
        }
    }
}

fn record_webcam_disconnect(
    stopped: &AtomicBool,
    disconnected: &AtomicBool,
    stream_error: &Mutex<Option<String>>,
    recording: &Mutex<WebcamRecordingState>,
    recording_active: &AtomicBool,
    error_message: String,
) {
    if stopped.load(Ordering::Acquire) {
        return;
    }
    if let Ok(mut slot) = stream_error.lock() {
        *slot = Some(error_message);
    }
    disconnected.store(true, Ordering::Release);
    finish_webcam_audio_recorder(recording, recording_active, None);
}

#[allow(clippy::too_many_arguments)]
fn run_webcam_capture_loop(
    device_index: usize,
    voip_target: Option<(u32, u32)>,
    voip_nv12_tx: Option<std::sync::mpsc::SyncSender<(u32, u32, Vec<u8>)>>,
    latest_frame: WebcamFrameSlot,
    recording: Arc<Mutex<WebcamRecordingState>>,
    recording_active: Arc<AtomicBool>,
    stopped: Arc<AtomicBool>,
    disconnected: Arc<AtomicBool>,
    stream_error: Arc<Mutex<Option<String>>>,
    cap_reached: Arc<AtomicBool>,
    init_tx: mpsc::SyncSender<anyhow::Result<()>>,
) {
    let _com = match ComGuard::init() {
        Ok(g) => g,
        Err(e) => {
            let _ = init_tx.send(Err(anyhow::anyhow!(e)));
            return;
        }
    };
    let _mta = match MtaGuard::acquire() {
        Ok(g) => g,
        Err(e) => {
            let _ = init_tx.send(Err(anyhow::anyhow!(e)));
            return;
        }
    };
    let _mf = match MfSessionGuard::start() {
        Ok(g) => g,
        Err(e) => {
            let _ = init_tx.send(Err(anyhow::anyhow!(e)));
            return;
        }
    };

    let mut source_guard = MediaSourceGuard(None);
    let media_source = match with_video_capture_activates(|activates| {
        if activates.is_empty() {
            return Err(anyhow::anyhow!("Không tìm thấy camera nào khả dụng"));
        }
        let activate = activates
            .get(device_index)
            .and_then(|slot| slot.as_ref())
            .ok_or_else(|| {
                anyhow::anyhow!(
                    "Chỉ số camera không hợp lệ ({} >= {})",
                    device_index,
                    activates.len()
                )
            })?;
        let source: IMFMediaSource = unsafe { activate.ActivateObject() }
            .map_err(|e| anyhow::anyhow!("Không kích hoạt được thiết bị camera: {e}"))?;
        Ok(source)
    }) {
        Ok(src) => src,
        Err(err) => {
            let _ = init_tx.send(Err(err));
            return;
        }
    };
    source_guard.0 = Some(media_source.clone());

    let mut reader_attrs = None;
    if let Err(e) = unsafe { MFCreateAttributes(&mut reader_attrs, 2) } {
        let _ = init_tx.send(Err(anyhow::anyhow!(
            "Không tạo được thuộc tính đọc camera: {e}"
        )));
        return;
    }
    let Some(reader_attrs) = reader_attrs else {
        let _ = init_tx.send(Err(anyhow::anyhow!("Thuộc tính đọc camera rỗng")));
        return;
    };
    if let Err(e) = (|| -> windows::core::Result<()> {
        unsafe {
            reader_attrs.SetUINT32(&MF_SOURCE_READER_ENABLE_VIDEO_PROCESSING, 1)?;
            reader_attrs.SetUINT32(&MF_READWRITE_ENABLE_HARDWARE_TRANSFORMS, 1)?;
        }
        Ok(())
    })() {
        let _ = init_tx.send(Err(anyhow::anyhow!(
            "Không cấu hình được bộ đọc luồng camera: {e}"
        )));
        return;
    }

    let reader: IMFSourceReader =
        match unsafe { MFCreateSourceReaderFromMediaSource(&media_source, &reader_attrs) } {
            Ok(r) => r,
            Err(e) => {
                let _ = init_tx.send(Err(anyhow::anyhow!(
                    "Không mở được luồng dữ liệu camera: {e}"
                )));
                return;
            }
        };
    drop(media_source);

    if let Err(e) = unsafe {
        let _ = reader.SetStreamSelection(MF_SOURCE_READER_ALL_STREAMS.0 as u32, false);
        reader.SetStreamSelection(MF_SOURCE_READER_FIRST_VIDEO_STREAM.0 as u32, true)
    } {
        let _ = init_tx.send(Err(anyhow::anyhow!(
            "Không chọn được luồng video từ camera: {e}"
        )));
        return;
    }

    let mut fmt = match if let Some((tw, th)) = voip_target {
        negotiate_voip_webcam_stream_format(&reader, tw, th)
    } else {
        negotiate_webcam_stream_format(&reader, false)
    } {
        Ok(f) => f,
        Err(e) => {
            let _ = init_tx.send(Err(anyhow::anyhow!(e)));
            return;
        }
    };

    let _ = init_tx.send(Ok(()));

    while !stopped.load(Ordering::Acquire) {
        let mut flags = 0u32;
        let mut sample_opt = None;
        let read_res = unsafe {
            reader.ReadSample(
                MF_SOURCE_READER_FIRST_VIDEO_STREAM.0 as u32,
                0,
                None,
                Some(&mut flags),
                None,
                Some(&mut sample_opt),
            )
        };
        if let Err(e) = read_res {
            tracing::warn!(error = %e, "Webcam ReadSample failed");
            record_webcam_disconnect(
                &stopped,
                &disconnected,
                &stream_error,
                &recording,
                &recording_active,
                format!("Camera đã ngắt kết nối hoặc gặp lỗi đọc dữ liệu: {e}"),
            );
            break;
        }
        if (flags & MF_SOURCE_READERF_ERROR.0 as u32) != 0 {
            tracing::warn!("Webcam stream reported MF_SOURCE_READERF_ERROR");
            record_webcam_disconnect(
                &stopped,
                &disconnected,
                &stream_error,
                &recording,
                &recording_active,
                "Luồng dữ liệu camera gặp lỗi thiết bị.".to_string(),
            );
            break;
        }
        if (flags & MF_SOURCE_READERF_CURRENTMEDIATYPECHANGED.0 as u32) != 0
            && let Ok(updated) = read_webcam_stream_format(&reader)
        {
            fmt = updated;
        }

        if let Some(sample) = sample_opt {
            if stopped.load(Ordering::Acquire) {
                break;
            }
            let (voip_nv12, decoded) = if fmt.pixel_format == WebcamPixelFormat::Nv12 {
                let Ok((raw, stride, y_plane_height)) =
                    read_mf_nv12_sample(&sample, fmt.width, fmt.height, fmt.abs_stride)
                else {
                    continue;
                };
                let voip_nv12 = if voip_nv12_tx.is_some() {
                    extract_packed_nv12_even_with_plane_height(
                        &raw,
                        fmt.width,
                        fmt.height,
                        stride,
                        y_plane_height,
                    )
                    .ok()
                } else {
                    None
                };
                let decoded = nv12_to_rgba_with_layout(
                    &raw,
                    fmt.width,
                    fmt.height,
                    stride,
                    y_plane_height,
                    fmt.color_space,
                );
                (voip_nv12, decoded)
            } else {
                let Ok(buffer) = (unsafe { sample.ConvertToContiguousBuffer() }) else {
                    continue;
                };
                let mut ptr: *mut u8 = std::ptr::null_mut();
                let mut cur_len = 0u32;
                if unsafe { buffer.Lock(&mut ptr, None, Some(&mut cur_len)) }.is_err() {
                    continue;
                }
                let lock_guard = MediaBufferLockGuard { buf: &buffer };
                if ptr.is_null() || cur_len == 0 {
                    continue;
                }
                let raw = unsafe { std::slice::from_raw_parts(ptr, cur_len as usize) };
                let decoded = decode_webcam_buffer_to_rgba(raw, fmt);
                drop(lock_guard);
                (None, decoded)
            };

            let Ok(rgba) = decoded else {
                continue;
            };

            let rec_active = recording_active.load(Ordering::Acquire);
            if let Some(ref tx) = voip_nv12_tx {
                if let Some((even_w, even_h, nv12)) = voip_nv12 {
                    let _ = tx.try_send((even_w, even_h, nv12));
                } else if let Ok((even_w, even_h, even_rgba)) =
                    crop_rgba_even(&rgba, fmt.width, fmt.height)
                    && let Ok(nv12) = rgba_to_nv12(&even_rgba, even_w, even_h)
                {
                    let _ = tx.try_send((even_w, even_h, nv12));
                }
            }

            if rec_active
                && let Ok((even_w, even_h, even_rgba)) = crop_rgba_even(&rgba, fmt.width, fmt.height)
                && let Ok(nv12) = rgba_to_nv12(&even_rgba, even_w, even_h)
            {
                let cap_audio = if let Ok(mut rec) = recording.lock()
                    && rec.active
                    && let Some(started_at) = rec.started_at
                {
                    let elapsed_ms =
                        u64::try_from(started_at.elapsed().as_millis()).unwrap_or(u64::MAX);
                    match rec.append_frame_or_check_cap(elapsed_ms, even_w, even_h, nv12) {
                        Ok(()) => None,
                        Err(audio_rec) => {
                            cap_reached.store(true, Ordering::Release);
                            Some(audio_rec)
                        }
                    }
                } else {
                    None
                };
                if let Some(audio_rec) = cap_audio {
                    finish_webcam_audio_recorder(&recording, &recording_active, audio_rec);
                }
            }

            if let Ok(mut latest) = latest_frame.lock() {
                *latest = Some((fmt.width, fmt.height, rgba));
            }
        } else if (flags & MF_SOURCE_READERF_ENDOFSTREAM.0 as u32) != 0 {
            tracing::warn!("Webcam stream ended unexpectedly (MF_SOURCE_READERF_ENDOFSTREAM)");
            record_webcam_disconnect(
                &stopped,
                &disconnected,
                &stream_error,
                &recording,
                &recording_active,
                "Camera đã ngắt kết nối đột ngột.".to_string(),
            );
            break;
        } else {
            thread::sleep(std::time::Duration::from_millis(2));
        }
    }
}

fn pack_u32_pair(hi: u32, lo: u32) -> u64 {
    (u64::from(hi) << 32) | u64::from(lo)
}

fn configure_h264_output_type(
    width: u32,
    height: u32,
    fps: u32,
    bitrate: u32,
) -> anyhow::Result<IMFMediaType> {
    configure_h264_output_type_with_profile(width, height, fps, bitrate, eAVEncH264VProfile_Main.0 as u32)
}

fn configure_h264_output_type_with_profile(
    width: u32,
    height: u32,
    fps: u32,
    bitrate: u32,
    profile: u32,
) -> anyhow::Result<IMFMediaType> {
    let media_type = unsafe { MFCreateMediaType() }
        .map_err(|e| anyhow::anyhow!("Không tạo được kiểu đầu ra H.264: {e}"))?;
    let attrs: &IMFAttributes = (&media_type).into();
    (|| -> windows::core::Result<()> {
        unsafe {
            attrs.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Video)?;
            attrs.SetGUID(&MF_MT_SUBTYPE, &MFVideoFormat_H264)?;
            attrs.SetUINT32(&MF_MT_AVG_BITRATE, bitrate)?;
            attrs.SetUINT32(&MF_MT_INTERLACE_MODE, MFVideoInterlace_Progressive.0 as u32)?;
            attrs.SetUINT64(&MF_MT_FRAME_SIZE, pack_u32_pair(width, height))?;
            attrs.SetUINT64(&MF_MT_FRAME_RATE, pack_u32_pair(fps, 1))?;
            attrs.SetUINT64(&MF_MT_PIXEL_ASPECT_RATIO, pack_u32_pair(1, 1))?;
            attrs.SetUINT32(&MF_MT_MPEG2_PROFILE, profile)?;
        }
        Ok(())
    })()
    .map_err(|e| anyhow::anyhow!("Lỗi cấu hình luồng H.264: {e}"))?;
    Ok(media_type)
}

fn configure_raw_video_input_type(
    subtype: &GUID,
    width: u32,
    height: u32,
    fps: u32,
    stride: u32,
) -> anyhow::Result<IMFMediaType> {
    let media_type = unsafe { MFCreateMediaType() }
        .map_err(|e| anyhow::anyhow!("Không tạo được kiểu đầu vào video: {e}"))?;
    let attrs: &IMFAttributes = (&media_type).into();
    (|| -> windows::core::Result<()> {
        unsafe {
            attrs.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Video)?;
            attrs.SetGUID(&MF_MT_SUBTYPE, subtype)?;
            attrs.SetUINT32(&MF_MT_INTERLACE_MODE, MFVideoInterlace_Progressive.0 as u32)?;
            attrs.SetUINT64(&MF_MT_FRAME_SIZE, pack_u32_pair(width, height))?;
            attrs.SetUINT64(&MF_MT_FRAME_RATE, pack_u32_pair(fps, 1))?;
            attrs.SetUINT64(&MF_MT_PIXEL_ASPECT_RATIO, pack_u32_pair(1, 1))?;
            attrs.SetUINT32(&MF_MT_DEFAULT_STRIDE, stride)?;
        }
        Ok(())
    })()
    .map_err(|e| anyhow::anyhow!("Lỗi cấu hình khung hình đầu vào H.264: {e}"))?;
    Ok(media_type)
}

#[allow(clippy::too_many_arguments)]
fn try_open_h264_sink_writer(
    wide_url: &[u16],
    width: u32,
    height: u32,
    fps: u32,
    bitrate: u32,
    use_hw: bool,
    input_is_nv12: bool,
    with_audio: bool,
) -> anyhow::Result<(IMFSinkWriter, u32, Option<u32>)> {
    let mut writer_attrs = None;
    unsafe { MFCreateAttributes(&mut writer_attrs, 3) }
        .map_err(|e| anyhow::anyhow!("Không tạo được thuộc tính SinkWriter MP4: {e}"))?;
    let writer_attrs =
        writer_attrs.ok_or_else(|| anyhow::anyhow!("Thuộc tính SinkWriter MP4 rỗng"))?;
    (|| -> windows::core::Result<()> {
        unsafe {
            writer_attrs.SetGUID(&MF_TRANSCODE_CONTAINERTYPE, &MFTranscodeContainerType_MPEG4)?;
            writer_attrs.SetUINT32(
                &MF_READWRITE_ENABLE_HARDWARE_TRANSFORMS,
                u32::from(use_hw),
            )?;
            writer_attrs.SetUINT32(&MF_SINK_WRITER_DISABLE_THROTTLING, 1)?;
        }
        Ok(())
    })()
    .map_err(|e| anyhow::anyhow!("Không cấu hình được thuộc tính MP4: {e}"))?;

    let writer: IMFSinkWriter =
        unsafe { MFCreateSinkWriterFromURL(PCWSTR(wide_url.as_ptr()), None, &writer_attrs) }
            .map_err(|e| anyhow::anyhow!("Không tạo được SinkWriter MP4: {e}"))?;

    let out_type = configure_h264_output_type(width, height, fps, bitrate)?;
    let stream_index = unsafe { writer.AddStream(&out_type) }
        .map_err(|e| anyhow::anyhow!("Không thêm được luồng H.264 vào MP4: {e}"))?;

    let (in_subtype, stride) = if input_is_nv12 {
        (&MFVideoFormat_NV12, width)
    } else {
        (&MFVideoFormat_RGB32, width * 4)
    };
    let in_type = configure_raw_video_input_type(in_subtype, width, height, fps, stride)?;
    unsafe { writer.SetInputMediaType(stream_index, &in_type, None) }
        .map_err(|e| anyhow::anyhow!("Bộ mã hóa H.264 không chấp nhận định dạng đầu vào: {e}"))?;

    let audio_stream_index = if with_audio {
        let aac_out = configure_aac_output_type().map_err(|e| anyhow::anyhow!(e))?;
        let audio_idx = unsafe { writer.AddStream(&aac_out) }
            .map_err(|e| anyhow::anyhow!("Không thêm được luồng AAC vào MP4: {e}"))?;
        let pcm_in = configure_pcm_44k_input_type().map_err(|e| anyhow::anyhow!(e))?;
        unsafe { writer.SetInputMediaType(audio_idx, &pcm_in, None) }
            .map_err(|e| anyhow::anyhow!("Bộ mã hóa AAC MP4 không chấp nhận PCM: {e}"))?;
        Some(audio_idx)
    } else {
        None
    };

    unsafe { writer.BeginWriting() }
        .map_err(|e| anyhow::anyhow!("Không bắt đầu ghi tệp MP4: {e}"))?;
    Ok((writer, stream_index, audio_stream_index))
}

fn encode_nv12_frames_to_h264_mp4(
    frames: &[RecordedNv12Frame],
    pcm_44k: &[i16],
) -> anyhow::Result<PathBuf> {
    let first = frames
        .first()
        .ok_or_else(|| anyhow::anyhow!("Không có khung hình nào để mã hóa MP4"))?;
    let enc_w = first.width & !1;
    let enc_h = first.height & !1;
    if enc_w < 2 || enc_h < 2 {
        return Err(anyhow::anyhow!("Độ phân giải khung hình quay video không hợp lệ"));
    }

    let first_ms = first.timestamp_ms;
    let last_ms = frames.last().map_or(first_ms, |f| f.timestamp_ms);
    let span_ms = last_ms.saturating_sub(first_ms);
    let fps = if frames.len() >= 2 && span_ms >= 50 {
        (((frames.len() - 1) as f64 * 1000.0) / span_ms as f64)
            .round()
            .clamp(5.0, 60.0) as u32
    } else {
        30
    };
    let bitrate = ((u64::from(enc_w) * u64::from(enc_h) * 4).clamp(1_000_000, 6_000_000)) as u32;

    let mut pts_hns = Vec::with_capacity(frames.len());
    for frame in frames {
        let rel_ms = frame.timestamp_ms.saturating_sub(first_ms);
        let mut t = i64::try_from(rel_ms)
            .unwrap_or(i64::MAX / 10_000)
            .saturating_mul(10_000);
        if let Some(&prev) = pts_hns.last()
            && t <= prev
        {
            t = prev + 10_000;
        }
        pts_hns.push(t);
    }
    let default_dur_hns = (10_000_000i64 / i64::from(fps)).max(10_000);
    let total_video_hns = pts_hns.last().copied().unwrap_or(0).saturating_add(default_dur_hns);
    let max_audio_samples =
        ((total_video_hns.max(0) as u128 * u128::from(AAC_TARGET_SAMPLE_RATE)) / 10_000_000)
            as usize;
    let audio_pcm = if max_audio_samples > 0 {
        &pcm_44k[..pcm_44k.len().min(max_audio_samples)]
    } else {
        &[]
    };
    let has_audio = !audio_pcm.is_empty();

    let _com = ComGuard::init().map_err(|e| anyhow::anyhow!(e))?;
    let _mta = MtaGuard::acquire().map_err(|e| anyhow::anyhow!(e))?;
    let _mf = MfSessionGuard::start().map_err(|e| anyhow::anyhow!(e))?;

    let out_path = make_unique_temp_path("zalorust_cam_rec", "mp4");
    let mut cleanup_guard = ConditionalTempFileGuard::new(out_path.clone());
    let wide_url = path_to_wide_null(&out_path);

    {
        let mut opened = None;
        let mut last_err = None;
        for &(use_hw, use_nv12) in &[(true, true), (false, true), (false, false)] {
            if has_audio {
                let _ = std::fs::remove_file(&out_path);
                if let Ok((writer, v_idx, a_idx)) = try_open_h264_sink_writer(
                    &wide_url, enc_w, enc_h, fps, bitrate, use_hw, use_nv12, true,
                ) {
                    opened = Some((writer, v_idx, a_idx, use_nv12));
                    break;
                }
            }
            let _ = std::fs::remove_file(&out_path);
            match try_open_h264_sink_writer(
                &wide_url, enc_w, enc_h, fps, bitrate, use_hw, use_nv12, false,
            ) {
                Ok((writer, v_idx, a_idx)) => {
                    opened = Some((writer, v_idx, a_idx, use_nv12));
                    break;
                }
                Err(err) => {
                    last_err = Some(err);
                }
            }
        }
        let (writer, stream_index, audio_stream_index, input_is_nv12) = opened.ok_or_else(|| {
            last_err.unwrap_or_else(|| anyhow::anyhow!("Không khởi tạo được bộ mã hóa H.264 MP4"))
        })?;

        const AUDIO_CHUNK_FRAMES: usize = 4410;
        let mut audio_offset: usize = 0;
        let write_audio_until = |target_hns: i64, offset: &mut usize| -> anyhow::Result<()> {
            let Some(a_idx) = audio_stream_index else {
                return Ok(());
            };
            while *offset < audio_pcm.len() {
                let hns_time = ((*offset as i64) * 10_000_000) / i64::from(AAC_TARGET_SAMPLE_RATE);
                if hns_time > target_hns {
                    break;
                }
                let end = (*offset + AUDIO_CHUNK_FRAMES).min(audio_pcm.len());
                let chunk = &audio_pcm[*offset..end];
                let hns_dur =
                    ((chunk.len() as i64) * 10_000_000) / i64::from(AAC_TARGET_SAMPLE_RATE);
                let audio_sample = create_pcm_i16_mf_sample(chunk, hns_time, hns_dur.max(1))
                    .map_err(|e| anyhow::anyhow!(e))?;
                unsafe { writer.WriteSample(a_idx, &audio_sample) }
                    .map_err(|e| anyhow::anyhow!("Lỗi ghi mẫu âm thanh AAC vào MP4: {e}"))?;
                *offset = end;
            }
            Ok(())
        };

        for (idx, frame) in frames.iter().enumerate() {
            write_audio_until(pts_hns[idx], &mut audio_offset)?;

            let normalized_nv12: std::borrow::Cow<'_, [u8]> =
                if frame.width == enc_w && frame.height == enc_h {
                    std::borrow::Cow::Borrowed(frame.nv12.as_slice())
                } else {
                    let rgba =
                        nv12_to_rgba(
                            &frame.nv12,
                            frame.width,
                            frame.height,
                            frame.width as usize,
                            YuvColorSpace::Bt601Limited,
                        )
                            .map_err(|e| anyhow::anyhow!(e))?;
                    let img = RgbaImage::from_raw(frame.width, frame.height, rgba)
                        .ok_or_else(|| anyhow::anyhow!("Không dựng được ảnh khung hình để co giãn"))?;
                    let resized = image::imageops::resize(&img, enc_w, enc_h, FilterType::Triangle);
                    let converted = rgba_to_nv12(resized.as_raw(), enc_w, enc_h)
                        .map_err(|e| anyhow::anyhow!(e))?;
                    std::borrow::Cow::Owned(converted)
                };

            let payload_bytes: std::borrow::Cow<'_, [u8]> = if input_is_nv12 {
                normalized_nv12
            } else {
                let mut rgba = nv12_to_rgba(
                    &normalized_nv12,
                    enc_w,
                    enc_h,
                    enc_w as usize,
                    YuvColorSpace::Bt601Limited,
                )
                    .map_err(|e| anyhow::anyhow!(e))?;
                for px in rgba.as_chunks_mut::<4>().0 {
                    px.swap(0, 2);
                }
                std::borrow::Cow::Owned(rgba)
            };

            let byte_len = u32::try_from(payload_bytes.len())
                .map_err(|_| anyhow::anyhow!("Kích thước khung hình vượt giới hạn bộ đệm MF"))?;
            let buffer: IMFMediaBuffer = unsafe { MFCreateMemoryBuffer(byte_len) }
                .map_err(|e| anyhow::anyhow!("Không cấp phát được bộ đệm MF: {e}"))?;
            {
                let mut dst_ptr: *mut u8 = std::ptr::null_mut();
                unsafe { buffer.Lock(&mut dst_ptr, None, None) }
                    .map_err(|e| anyhow::anyhow!("Không khóa được bộ đệm MF: {e}"))?;
                let _lock_guard = MediaBufferLockGuard { buf: &buffer };
                if dst_ptr.is_null() {
                    return Err(anyhow::anyhow!("Con trỏ bộ đệm MF rỗng"));
                }
                let dst_slice = unsafe { std::slice::from_raw_parts_mut(dst_ptr, byte_len as usize) };
                dst_slice.copy_from_slice(&payload_bytes);
            }
            unsafe { buffer.SetCurrentLength(byte_len) }
                .map_err(|e| anyhow::anyhow!("Không đặt được độ dài bộ đệm MF: {e}"))?;

            let sample: IMFSample = unsafe { MFCreateSample() }
                .map_err(|e| anyhow::anyhow!("Không tạo được IMFSample: {e}"))?;
            let dur_hns = if idx + 1 < pts_hns.len() {
                (pts_hns[idx + 1] - pts_hns[idx]).max(10_000)
            } else {
                default_dur_hns
            };
            (|| -> windows::core::Result<()> {
                unsafe {
                    sample.AddBuffer(&buffer)?;
                    sample.SetSampleTime(pts_hns[idx])?;
                    sample.SetSampleDuration(dur_hns)?;
                    writer.WriteSample(stream_index, &sample)?;
                }
                Ok(())
            })()
            .map_err(|e| anyhow::anyhow!("Lỗi ghi khung hình H.264 vào MP4: {e}"))?;
        }

        write_audio_until(i64::MAX, &mut audio_offset)?;

        unsafe { writer.Finalize() }
            .map_err(|e| anyhow::anyhow!("Không hoàn tất được tệp MP4: {e}"))?;
    }

    let meta = std::fs::metadata(&out_path)
        .map_err(|e| anyhow::anyhow!("Không kiểm tra được tệp MP4 sau khi ghi: {e}"))?;
    if meta.len() == 0 {
        return Err(anyhow::anyhow!("Tệp MP4 tạo ra bị rỗng"));
    }
    cleanup_guard.disarm();
    Ok(out_path)
}

const VOIP_CAPTURE_BUFFER_COUNT: usize = 6;

/// Real-time 20 ms WinMM `waveIn*` PCM audio capture stream for VoIP calls.
pub struct VoipPcmCapture {
    stopped: Arc<AtomicBool>,
    stop_event: SendHandle,
    worker: Mutex<Option<JoinHandle<()>>>,
}

impl VoipPcmCapture {
    /// Starts capturing 16-bit PCM audio in 20 ms chunks from `device_index` (or default `WAVE_MAPPER`).
    pub fn start(
        device_index: Option<u32>,
        sample_rate: u32,
        channels: u16,
        pcm_tx: std::sync::mpsc::SyncSender<Vec<i16>>,
    ) -> anyhow::Result<Self> {
        if sample_rate == 0 || channels == 0 {
            return Err(anyhow::anyhow!(
                "Thông số thu âm VoIP không hợp lệ ({sample_rate} Hz, {channels} kênh)"
            ));
        }
        if unsafe { waveInGetNumDevs() } == 0 {
            return Err(anyhow::anyhow!(
                "Không tìm thấy micro. Vui lòng kết nối thiết bị thu âm."
            ));
        }

        let stop_event_handle = unsafe { CreateEventW(None, true, false, PCWSTR::null()) }
            .map_err(|e| anyhow::anyhow!("Không tạo được tín hiệu dừng thu âm VoIP: {e}"))?;
        let stop_event = SendHandle::from_handle(stop_event_handle);
        let worker_stop_event = SendHandle::from_handle(stop_event_handle);
        let stopped = Arc::new(AtomicBool::new(false));
        let worker_stopped = Arc::clone(&stopped);
        let (init_tx, init_rx) = mpsc::sync_channel::<anyhow::Result<()>>(1);

        let worker = thread::Builder::new()
            .name("zalo-voip-mic".to_string())
            .spawn(move || {
                run_voip_wavein_loop(
                    device_index,
                    sample_rate,
                    channels,
                    pcm_tx,
                    worker_stop_event,
                    worker_stopped,
                    init_tx,
                );
            })
            .map_err(|e| {
                let _ = unsafe { CloseHandle(stop_event_handle) };
                anyhow::anyhow!("Không khởi tạo được luồng thu âm VoIP: {e}")
            })?;

        match init_rx.recv() {
            Ok(Ok(())) => Ok(Self {
                stopped,
                stop_event,
                worker: Mutex::new(Some(worker)),
            }),
            Ok(Err(err)) => {
                stopped.store(true, Ordering::Release);
                let _ = unsafe { SetEvent(stop_event_handle) };
                let _ = worker.join();
                let _ = unsafe { CloseHandle(stop_event_handle) };
                Err(err)
            }
            Err(_) => {
                stopped.store(true, Ordering::Release);
                let _ = unsafe { SetEvent(stop_event_handle) };
                let _ = worker.join();
                let _ = unsafe { CloseHandle(stop_event_handle) };
                Err(anyhow::anyhow!("Luồng thu âm VoIP dừng đột ngột khi khởi động"))
            }
        }
    }

    /// Signals the WinMM capture loop to stop and joins its worker thread.
    pub fn stop(&self) {
        self.stopped.store(true, Ordering::Release);
        let h = self.stop_event.as_handle();
        if !h.is_invalid() {
            let _ = unsafe { SetEvent(h) };
        }
        if let Ok(mut guard) = self.worker.lock()
            && let Some(handle) = guard.take()
        {
            let _ = handle.join();
        }
    }
}

impl Drop for VoipPcmCapture {
    fn drop(&mut self) {
        self.stop();
        let h = self.stop_event.as_handle();
        if !h.is_invalid() {
            let _ = unsafe { CloseHandle(h) };
            self.stop_event = SendHandle::from_handle(HANDLE::default());
        }
    }
}

fn run_voip_wavein_loop(
    device_index: Option<u32>,
    sample_rate: u32,
    channels: u16,
    pcm_tx: mpsc::SyncSender<Vec<i16>>,
    stop_event_send: SendHandle,
    stopped: Arc<AtomicBool>,
    init_tx: mpsc::SyncSender<anyhow::Result<()>>,
) {
    let stop_event = stop_event_send.as_handle();
    let chunk_frames = (sample_rate / 50).max(1);
    let chunk_bytes = (chunk_frames as usize)
        .saturating_mul(usize::from(channels))
        .saturating_mul(2);
    let Ok(chunk_bytes_u32) = u32::try_from(chunk_bytes) else {
        let _ = init_tx.send(Err(anyhow::anyhow!("Kích thước bộ đệm VoIP vượt giới hạn")));
        return;
    };

    let data_event = match unsafe { CreateEventW(None, false, false, PCWSTR::null()) } {
        Ok(h) => h,
        Err(e) => {
            let _ = init_tx.send(Err(anyhow::anyhow!(
                "Không tạo được sự kiện bộ đệm thu âm VoIP: {e}"
            )));
            return;
        }
    };
    let _data_event_guard = HandleGuard(data_event);

    let block_align = channels.saturating_mul(2);
    let wfx = WAVEFORMATEX {
        wFormatTag: WAVE_FORMAT_PCM as u16,
        nChannels: channels,
        nSamplesPerSec: sample_rate,
        nAvgBytesPerSec: sample_rate.saturating_mul(u32::from(block_align)),
        nBlockAlign: block_align,
        wBitsPerSample: 16,
        cbSize: 0,
    };

    let mut hwi = HWAVEIN::default();
    let target_device_id = device_index.unwrap_or(WAVE_MAPPER);
    let open_res = unsafe {
        waveInOpen(
            Some(&mut hwi),
            target_device_id,
            &wfx,
            Some(data_event.0 as usize),
            None,
            CALLBACK_EVENT,
        )
    };
    if open_res != 0 || hwi.is_invalid() {
        let _ = init_tx.send(Err(anyhow::anyhow!(map_wavein_open_error(open_res))));
        return;
    }
    let _wave_guard = WaveInGuard(hwi);

    struct VoipPingPongBuf {
        hdr: Box<WAVEHDR>,
        data: Box<[u8]>,
        prepared: bool,
    }

    let hdr_size = u32::try_from(std::mem::size_of::<WAVEHDR>()).unwrap_or(0);
    let mut buffers: Vec<VoipPingPongBuf> = Vec::with_capacity(VOIP_CAPTURE_BUFFER_COUNT);
    for _ in 0..VOIP_CAPTURE_BUFFER_COUNT {
        let mut data = vec![0u8; chunk_bytes].into_boxed_slice();
        let mut hdr = Box::new(WAVEHDR {
            lpData: windows::core::PSTR(data.as_mut_ptr()),
            dwBufferLength: chunk_bytes_u32,
            ..Default::default()
        });
        let prep_res = unsafe { waveInPrepareHeader(hwi, hdr.as_mut(), hdr_size) };
        if prep_res != 0 {
            for b in &mut buffers {
                if b.prepared {
                    let _ = unsafe { waveInUnprepareHeader(hwi, b.hdr.as_mut(), hdr_size) };
                }
            }
            let _ = init_tx.send(Err(anyhow::anyhow!(
                "Không chuẩn bị được bộ đệm micro VoIP ({})",
                format_wavein_error(prep_res)
            )));
            return;
        }
        buffers.push(VoipPingPongBuf {
            hdr,
            data,
            prepared: true,
        });
    }

    for buf in &mut buffers {
        let add_res = unsafe { waveInAddBuffer(hwi, buf.hdr.as_mut(), hdr_size) };
        if add_res != 0 {
            let _ = unsafe { waveInReset(hwi) };
            for b in &mut buffers {
                if b.prepared {
                    let _ = unsafe { waveInUnprepareHeader(hwi, b.hdr.as_mut(), hdr_size) };
                }
            }
            let _ = init_tx.send(Err(anyhow::anyhow!(
                "Không nạp được bộ đệm micro VoIP ({})",
                format_wavein_error(add_res)
            )));
            return;
        }
    }

    let start_res = unsafe { waveInStart(hwi) };
    if start_res != 0 {
        let _ = unsafe { waveInReset(hwi) };
        for b in &mut buffers {
            if b.prepared {
                let _ = unsafe { waveInUnprepareHeader(hwi, b.hdr.as_mut(), hdr_size) };
            }
        }
        let _ = init_tx.send(Err(anyhow::anyhow!(map_wavein_open_error(start_res))));
        return;
    }

    let _ = init_tx.send(Ok(()));

    let wait_handles = [stop_event, data_event];
    let mut disconnected = false;
    while !stopped.load(Ordering::Acquire) && !disconnected {
        let wait = unsafe { WaitForMultipleObjects(&wait_handles, false, 100) };
        if wait == WAIT_OBJECT_0 || stopped.load(Ordering::Acquire) {
            break;
        }
        for buf in &mut buffers {
            if (buf.hdr.dwFlags & WHDR_DONE) == 0 {
                continue;
            }
            let recorded = (buf.hdr.dwBytesRecorded as usize).min(buf.data.len());
            let pair_bytes = recorded - (recorded % 2);
            if pair_bytes > 0 {
                let pcm: Vec<i16> = buf.data[..pair_bytes]
                    .as_chunks::<2>()
                    .0
                    .iter()
                    .map(|pair| i16::from_le_bytes(*pair))
                    .collect();
                if let Err(mpsc::TrySendError::Disconnected(_)) = pcm_tx.try_send(pcm) {
                    disconnected = true;
                }
            }
            buf.hdr.dwBytesRecorded = 0;
            buf.hdr.dwFlags &= !WHDR_DONE;
            if !disconnected && !stopped.load(Ordering::Acquire) {
                let _ = unsafe { waveInAddBuffer(hwi, buf.hdr.as_mut(), hdr_size) };
            }
        }
    }

    let _ = unsafe { waveInStop(hwi) };
    let _ = unsafe { waveInReset(hwi) };
    for buf in &mut buffers {
        if buf.prepared {
            let _ = unsafe { waveInUnprepareHeader(hwi, buf.hdr.as_mut(), hdr_size) };
            buf.prepared = false;
        }
    }
}

struct VariantGuard(VARIANT);

impl Drop for VariantGuard {
    fn drop(&mut self) {
        let _ = unsafe { VariantClear(&mut self.0) };
    }
}

fn make_variant_bool(val: bool) -> VariantGuard {
    let mut v = VARIANT::default();
    v.Anonymous = VARIANT_0 {
        Anonymous: std::mem::ManuallyDrop::new(VARIANT_0_0 {
            vt: VT_BOOL,
            wReserved1: 0,
            wReserved2: 0,
            wReserved3: 0,
            Anonymous: VARIANT_0_0_0 {
                boolVal: if val { VARIANT_TRUE } else { VARIANT_FALSE },
            },
        }),
    };
    VariantGuard(v)
}

fn make_variant_u32(val: u32) -> VariantGuard {
    let mut v = VARIANT::default();
    v.Anonymous = VARIANT_0 {
        Anonymous: std::mem::ManuallyDrop::new(VARIANT_0_0 {
            vt: VT_UI4,
            wReserved1: 0,
            wReserved2: 0,
            wReserved3: 0,
            Anonymous: VARIANT_0_0_0 { ulVal: val },
        }),
    };
    VariantGuard(v)
}

struct MftOutputBufferGuard(MFT_OUTPUT_DATA_BUFFER);

impl Drop for MftOutputBufferGuard {
    fn drop(&mut self) {
        let _ = self.0.pSample.take();
        let _ = self.0.pEvents.take();
    }
}

fn resolve_mft_stream_ids(mft: &IMFTransform) -> (u32, u32) {
    let mut in_count = 0u32;
    let mut out_count = 0u32;
    if unsafe { mft.GetStreamCount(&mut in_count, &mut out_count) }.is_err()
        || in_count == 0
        || out_count == 0
    {
        return (0, 0);
    }
    let mut in_ids = vec![0u32; in_count as usize];
    let mut out_ids = vec![0u32; out_count as usize];
    match unsafe { mft.GetStreamIDs(&mut in_ids, &mut out_ids) } {
        Ok(()) => (in_ids[0], out_ids[0]),
        Err(e) if e.code() == E_NOTIMPL => (0, 0),
        Err(_) => (0, 0),
    }
}

fn mft_provides_output_samples(out_info: MFT_OUTPUT_STREAM_INFO) -> bool {
    (out_info.dwFlags & MFT_OUTPUT_STREAM_PROVIDES_SAMPLES.0 as u32) != 0
        || (out_info.cbSize == 0
            && (out_info.dwFlags & MFT_OUTPUT_STREAM_CAN_PROVIDE_SAMPLES.0 as u32) != 0)
}

fn create_mf_sample_from_bytes(
    bytes: &[u8],
    timestamp_100ns: Option<i64>,
    duration_100ns: Option<i64>,
) -> anyhow::Result<IMFSample> {
    let byte_len = u32::try_from(bytes.len())
        .map_err(|_| anyhow::anyhow!("Kích thước dữ liệu khung hình vượt giới hạn bộ đệm MF"))?;
    let buffer: IMFMediaBuffer = unsafe { MFCreateMemoryBuffer(byte_len.max(1)) }
        .map_err(|e| anyhow::anyhow!("Không cấp phát được bộ đệm MF: {e}"))?;
    if !bytes.is_empty() {
        let mut dst_ptr: *mut u8 = std::ptr::null_mut();
        unsafe { buffer.Lock(&mut dst_ptr, None, None) }
            .map_err(|e| anyhow::anyhow!("Không khóa được bộ đệm MF: {e}"))?;
        let _lock_guard = MediaBufferLockGuard { buf: &buffer };
        if dst_ptr.is_null() {
            return Err(anyhow::anyhow!("Con trỏ bộ đệm MF rỗng"));
        }
        let dst_slice = unsafe { std::slice::from_raw_parts_mut(dst_ptr, byte_len as usize) };
        dst_slice.copy_from_slice(bytes);
    }
    unsafe { buffer.SetCurrentLength(byte_len) }
        .map_err(|e| anyhow::anyhow!("Không đặt được độ dài bộ đệm MF: {e}"))?;

    let sample: IMFSample =
        unsafe { MFCreateSample() }.map_err(|e| anyhow::anyhow!("Không tạo được IMFSample: {e}"))?;
    (|| -> windows::core::Result<()> {
        unsafe {
            sample.AddBuffer(&buffer)?;
            if let Some(ts) = timestamp_100ns {
                sample.SetSampleTime(ts)?;
            }
            if let Some(dur) = duration_100ns {
                sample.SetSampleDuration(dur)?;
            }
        }
        Ok(())
    })()
    .map_err(|e| anyhow::anyhow!("Không cấu hình được IMFSample: {e}"))?;
    Ok(sample)
}

fn allocate_mft_output_sample(min_bytes: u32) -> anyhow::Result<IMFSample> {
    let buffer: IMFMediaBuffer = unsafe { MFCreateMemoryBuffer(min_bytes.max(4096)) }
        .map_err(|e| anyhow::anyhow!("Không cấp phát được bộ đệm đầu ra MFT: {e}"))?;
    let sample: IMFSample = unsafe { MFCreateSample() }
        .map_err(|e| anyhow::anyhow!("Không tạo được mẫu đầu ra MFT: {e}"))?;
    unsafe { sample.AddBuffer(&buffer) }
        .map_err(|e| anyhow::anyhow!("Không gắn bộ đệm vào mẫu đầu ra MFT: {e}"))?;
    Ok(sample)
}

fn read_contiguous_sample_bytes(sample: &IMFSample) -> anyhow::Result<Vec<u8>> {
    let buffer = unsafe { sample.ConvertToContiguousBuffer() }
        .map_err(|e| anyhow::anyhow!("Không chuyển đổi được bộ đệm đầu ra MFT: {e}"))?;
    let mut ptr: *mut u8 = std::ptr::null_mut();
    let mut cur_len = 0u32;
    unsafe { buffer.Lock(&mut ptr, None, Some(&mut cur_len)) }
        .map_err(|e| anyhow::anyhow!("Không khóa được bộ đệm đầu ra MFT: {e}"))?;
    let _lock_guard = MediaBufferLockGuard { buf: &buffer };
    if ptr.is_null() || cur_len == 0 {
        return Ok(Vec::new());
    }
    let slice = unsafe { std::slice::from_raw_parts(ptr, cur_len as usize) };
    Ok(slice.to_vec())
}

fn instantiate_h264_encoder_mft() -> anyhow::Result<IMFTransform> {
    if let Ok(mft) = unsafe {
        CoCreateInstance::<_, IMFTransform>(&CLSID_MSH264EncoderMFT, None, CLSCTX_INPROC_SERVER)
    } {
        return Ok(mft);
    }
    let out_info = MFT_REGISTER_TYPE_INFO {
        guidMajorType: MFMediaType_Video,
        guidSubtype: MFVideoFormat_H264,
    };
    let mut activates_ptr: *mut Option<IMFActivate> = std::ptr::null_mut();
    let mut count = 0u32;
    let flags = MFT_ENUM_FLAG_SYNCMFT;
    unsafe {
        MFTEnumEx(
            MFT_CATEGORY_VIDEO_ENCODER,
            flags,
            None,
            Some(&out_info),
            &mut activates_ptr,
            &mut count,
        )
    }
    .map_err(|e| anyhow::anyhow!("Không tìm thấy bộ mã hóa H.264 Media Foundation: {e}"))?;
    let guard = ActivateArrayGuard {
        ptr: activates_ptr,
        count,
    };
    let slice = if guard.ptr.is_null() || guard.count == 0 {
        &[]
    } else {
        unsafe { std::slice::from_raw_parts(guard.ptr, guard.count as usize) }
    };
    for slot in slice {
        let Some(activate) = slot.as_ref() else {
            continue;
        };
        if let Ok(mft) = unsafe { activate.ActivateObject::<IMFTransform>() } {
            if let Ok(attrs) = unsafe { mft.GetAttributes() }
                && unsafe { attrs.GetUINT32(&MF_TRANSFORM_ASYNC) }.unwrap_or(0) != 0
            {
                let _ = unsafe { attrs.SetUINT32(&MF_TRANSFORM_ASYNC_UNLOCK, 1) };
            }
            return Ok(mft);
        }
    }
    Err(anyhow::anyhow!(
        "Không khởi tạo được bộ mã hóa H.264 Media Foundation"
    ))
}

/// Real-time low-latency Media Foundation H.264 Annex-B encoder for VoIP video streams.
pub struct VoipH264Encoder {
    mft: IMFTransform,
    in_stream_id: u32,
    out_stream_id: u32,
    width: u32,
    height: u32,
    fps: u32,
    bitrate: u32,
    profile: u32,
    frame_duration_100ns: i64,
    out_info: MFT_OUTPUT_STREAM_INFO,
    cached_sps: Option<Vec<u8>>,
    cached_pps: Option<Vec<u8>>,
    _mf: MfSessionGuard,
    _mta: MtaGuard,
}

unsafe impl Send for VoipH264Encoder {}

fn apply_encoder_codec_api(mft: &IMFTransform, fps: u32, bitrate: u32) {
    if let Ok(codec_api) = mft.cast::<ICodecAPI>() {
        let low_lat_u32 = make_variant_u32(1);
        if unsafe { codec_api.SetValue(&CODECAPI_AVLowLatencyMode, &low_lat_u32.0) }.is_err() {
            let low_lat_bool = make_variant_bool(true);
            let _ = unsafe { codec_api.SetValue(&CODECAPI_AVLowLatencyMode, &low_lat_bool.0) };
        }
        let real_time = make_variant_bool(true);
        let _ = unsafe { codec_api.SetValue(&CODECAPI_AVEncCommonRealTime, &real_time.0) };
        let cbr = make_variant_u32(eAVEncCommonRateControlMode_CBR.0 as u32);
        let _ = unsafe { codec_api.SetValue(&CODECAPI_AVEncCommonRateControlMode, &cbr.0) };
        let mean_br = make_variant_u32(bitrate);
        let _ = unsafe { codec_api.SetValue(&CODECAPI_AVEncCommonMeanBitRate, &mean_br.0) };
        let max_br = make_variant_u32((bitrate.saturating_mul(3) / 2).min(12_000_000));
        let _ = unsafe { codec_api.SetValue(&CODECAPI_AVEncCommonMaxBitRate, &max_br.0) };
        let buf_size = make_variant_u32((bitrate / 32).clamp(16_384, 131_072));
        let _ = unsafe { codec_api.SetValue(&CODECAPI_AVEncCommonBufferSize, &buf_size.0) };
        let qvs = make_variant_u32(35);
        let _ = unsafe { codec_api.SetValue(&CODECAPI_AVEncCommonQualityVsSpeed, &qvs.0) };
        let max_qp = make_variant_u32(40);
        let _ = unsafe { codec_api.SetValue(&CODECAPI_AVEncVideoMaxQP, &max_qp.0) };
        let gop = make_variant_u32((fps * 3).clamp(45, 90));
        let _ = unsafe { codec_api.SetValue(&CODECAPI_AVEncMPVGOPSize, &gop.0) };
        let b_frames = make_variant_u32(0);
        let _ = unsafe { codec_api.SetValue(&CODECAPI_AVEncMPVDefaultBPictureCount, &b_frames.0) };
    }
}

impl VoipH264Encoder {
    /// Creates and starts a low-latency H.264 Baseline MFT encoder expecting NV12 frames.
    pub fn new(width: u32, height: u32, fps: u32, bitrate: u32) -> anyhow::Result<Self> {
        if width < 2 || height < 2 || !width.is_multiple_of(2) || !height.is_multiple_of(2) {
            return Err(anyhow::anyhow!(
                "Kích thước khung hình H.264 phải là số chẵn >= 2 (nhận {width}x{height})"
            ));
        }
        let safe_fps = fps.clamp(1, 60);
        let safe_bitrate = bitrate.clamp(100_000, 12_000_000);
        let mta = MtaGuard::acquire().map_err(|e| anyhow::anyhow!(e))?;
        let mf = MfSessionGuard::start().map_err(|e| anyhow::anyhow!(e))?;

        let mft = instantiate_h264_encoder_mft()?;
        if let Ok(attrs) = unsafe { mft.GetAttributes() } {
            let _ = unsafe { attrs.SetUINT32(&MF_LOW_LATENCY, 1) };
        }
        apply_encoder_codec_api(&mft, safe_fps, safe_bitrate);

        let (in_stream_id, out_stream_id) = resolve_mft_stream_ids(&mft);

        let mut profile = eAVEncH264VProfile_Base.0 as u32;
        let base_out_type = configure_h264_output_type_with_profile(
            width,
            height,
            safe_fps,
            safe_bitrate,
            profile,
        )?;
        if let Err(base_err) = unsafe { mft.SetOutputType(out_stream_id, &base_out_type, 0) } {
            profile = eAVEncH264VProfile_Main.0 as u32;
            let main_out_type = configure_h264_output_type_with_profile(
                width,
                height,
                safe_fps,
                safe_bitrate,
                profile,
            )?;
            unsafe { mft.SetOutputType(out_stream_id, &main_out_type, 0) }.map_err(|_| {
                anyhow::anyhow!("Bộ mã hóa H.264 không chấp nhận kiểu đầu ra: {base_err}")
            })?;
        }

        let in_type = configure_raw_video_input_type(
            &MFVideoFormat_NV12,
            width,
            height,
            safe_fps,
            width,
        )?;
        unsafe { mft.SetInputType(in_stream_id, &in_type, 0) }
            .map_err(|e| anyhow::anyhow!("Bộ mã hóa H.264 không chấp nhận đầu vào NV12: {e}"))?;

        apply_encoder_codec_api(&mft, safe_fps, safe_bitrate);

        unsafe { mft.ProcessMessage(MFT_MESSAGE_NOTIFY_BEGIN_STREAMING, 0) }
            .map_err(|e| anyhow::anyhow!("Không khởi động luồng mã hóa H.264: {e}"))?;
        unsafe { mft.ProcessMessage(MFT_MESSAGE_NOTIFY_START_OF_STREAM, 0) }
            .map_err(|e| anyhow::anyhow!("Không bắt đầu phiên mã hóa H.264: {e}"))?;

        let out_info = unsafe { mft.GetOutputStreamInfo(out_stream_id) }.unwrap_or_default();

        Ok(Self {
            mft,
            in_stream_id,
            out_stream_id,
            width,
            height,
            fps: safe_fps,
            bitrate: safe_bitrate,
            profile,
            frame_duration_100ns: (10_000_000i64 / i64::from(safe_fps)).max(1),
            out_info,
            cached_sps: None,
            cached_pps: None,
            _mf: mf,
            _mta: mta,
        })
    }

    /// Updates encoder CBR bitrate dynamically when the clamped target changes by at least 10%.
    pub fn set_bitrate(&mut self, bitrate: u32) {
        let clamped = bitrate.clamp(150_000, 2_000_000);
        if clamped.abs_diff(self.bitrate).saturating_mul(10) < self.bitrate {
            return;
        }
        self.bitrate = clamped;
        if let Ok(codec_api) = self.mft.cast::<ICodecAPI>() {
            let mean_br = make_variant_u32(clamped);
            let _ = unsafe { codec_api.SetValue(&CODECAPI_AVEncCommonMeanBitRate, &mean_br.0) };
            let max_br = make_variant_u32((clamped.saturating_mul(3) / 2).min(12_000_000));
            let _ = unsafe { codec_api.SetValue(&CODECAPI_AVEncCommonMaxBitRate, &max_br.0) };
            let buf_size = make_variant_u32((clamped / 32).clamp(16_384, 131_072));
            let _ = unsafe { codec_api.SetValue(&CODECAPI_AVEncCommonBufferSize, &buf_size.0) };
        }
    }

    /// Flushes buffered frames from the encoder MFT and resets cached parameter sets.
    pub fn flush(&mut self) {
        let _ = unsafe { self.mft.ProcessMessage(MFT_MESSAGE_COMMAND_FLUSH, 0) };
        let _ = unsafe { self.mft.ProcessMessage(MFT_MESSAGE_NOTIFY_START_OF_STREAM, 0) };
        self.cached_sps = None;
        self.cached_pps = None;
    }

    /// Encodes a tightly packed NV12 frame into one or more Annex-B H.264 byte packets.
    pub fn encode_nv12(
        &mut self,
        nv12: &[u8],
        width: u32,
        height: u32,
        timestamp_100ns: i64,
        force_keyframe: bool,
    ) -> anyhow::Result<Vec<Vec<u8>>> {
        if width < 2 || height < 2 || !width.is_multiple_of(2) || !height.is_multiple_of(2) {
            return Err(anyhow::anyhow!(
                "Kích thước khung hình NV12 phải là số chẵn >= 2 (nhận {width}x{height})"
            ));
        }
        let expected_len = (width as usize)
            .checked_mul(height as usize)
            .and_then(|y| y.checked_mul(3))
            .map(|n| n / 2)
            .ok_or_else(|| anyhow::anyhow!("Kích thước khung hình NV12 bị tràn"))?;
        if nv12.len() < expected_len {
            return Err(anyhow::anyhow!(
                "Bộ đệm NV12 quá ngắn ({} < {expected_len})",
                nv12.len()
            ));
        }

        if width != self.width || height != self.height {
            let _ = unsafe { self.mft.ProcessMessage(MFT_MESSAGE_COMMAND_DRAIN, 0) };
            *self = Self::new(width, height, self.fps, self.bitrate)?;
        }

        if force_keyframe && let Ok(codec_api) = self.mft.cast::<ICodecAPI>() {
            let kf_u32 = make_variant_u32(1);
            if unsafe { codec_api.SetValue(&CODECAPI_AVEncVideoForceKeyFrame, &kf_u32.0) }.is_err()
            {
                let kf_bool = make_variant_bool(true);
                let _ =
                    unsafe { codec_api.SetValue(&CODECAPI_AVEncVideoForceKeyFrame, &kf_bool.0) };
            }
        }

        let in_sample = create_mf_sample_from_bytes(
            &nv12[..expected_len],
            Some(timestamp_100ns),
            Some(self.frame_duration_100ns),
        )?;

        let mut packets = Vec::new();
        let input_res = unsafe { self.mft.ProcessInput(self.in_stream_id, &in_sample, 0) };
        if let Err(err) = input_res {
            if err.code() == MF_E_NOTACCEPTING {
                self.drain_output(&mut packets)?;
                unsafe { self.mft.ProcessInput(self.in_stream_id, &in_sample, 0) }.map_err(
                    |e| anyhow::anyhow!("Bộ mã hóa H.264 từ chối khung hình đầu vào: {e}"),
                )?;
            } else {
                return Err(anyhow::anyhow!(
                    "Lỗi nạp khung hình vào bộ mã hóa H.264: {err}"
                ));
            }
        }

        self.drain_output(&mut packets)?;
        Ok(packets)
    }

    fn drain_output(&mut self, packets: &mut Vec<Vec<u8>>) -> anyhow::Result<()> {
        for _ in 0..32 {
            let provides_samples = mft_provides_output_samples(self.out_info);
            let sample_for_call = if provides_samples {
                None
            } else {
                let min_bytes = self
                    .out_info
                    .cbSize
                    .max(self.width.saturating_mul(self.height).max(65_536));
                Some(allocate_mft_output_sample(min_bytes)?)
            };
            let mut out_buf = MftOutputBufferGuard(MFT_OUTPUT_DATA_BUFFER {
                dwStreamID: self.out_stream_id,
                pSample: std::mem::ManuallyDrop::new(sample_for_call),
                dwStatus: 0,
                pEvents: std::mem::ManuallyDrop::new(None),
            });
            let mut status = 0u32;
            let res = unsafe {
                self.mft.ProcessOutput(
                    0,
                    std::slice::from_mut(&mut out_buf.0),
                    &mut status,
                )
            };
            match res {
                Ok(()) => {
                    let format_changed =
                        (out_buf.0.dwStatus & MFT_OUTPUT_DATA_BUFFER_FORMAT_CHANGE.0 as u32) != 0;
                    if let Some(sample) = out_buf.0.pSample.take() {
                        let bytes = read_contiguous_sample_bytes(&sample)?;
                        if !bytes.is_empty() {
                            packets.push(ensure_sps_pps_on_idr(
                                bytes,
                                &mut self.cached_sps,
                                &mut self.cached_pps,
                            ));
                        }
                    }
                    if format_changed {
                        self.reapply_output_type();
                    }
                }
                Err(e) if e.code() == MF_E_TRANSFORM_NEED_MORE_INPUT => break,
                Err(e) if e.code() == MF_E_TRANSFORM_STREAM_CHANGE => {
                    self.reapply_output_type();
                }
                Err(e) => {
                    return Err(anyhow::anyhow!("Lỗi xuất gói H.264 từ MFT: {e}"));
                }
            }
        }
        Ok(())
    }

    fn reapply_output_type(&mut self) {
        let applied = configure_h264_output_type_with_profile(
            self.width,
            self.height,
            self.fps,
            self.bitrate,
            self.profile,
        )
        .ok()
        .is_some_and(|out_type| {
            unsafe { self.mft.SetOutputType(self.out_stream_id, &out_type, 0) }.is_ok()
        });
        if !applied
            && let Ok(new_type) = unsafe { self.mft.GetOutputAvailableType(self.out_stream_id, 0) }
        {
            let _ = unsafe { self.mft.SetOutputType(self.out_stream_id, &new_type, 0) };
        }
        self.out_info =
            unsafe { self.mft.GetOutputStreamInfo(self.out_stream_id) }.unwrap_or_default();
    }
}

impl Drop for VoipH264Encoder {
    fn drop(&mut self) {
        let _ = unsafe { self.mft.ProcessMessage(MFT_MESSAGE_NOTIFY_END_OF_STREAM, 0) };
        let _ = unsafe { self.mft.ProcessMessage(MFT_MESSAGE_NOTIFY_END_STREAMING, 0) };
    }
}

fn ensure_sps_pps_on_idr(
    annex_b: Vec<u8>,
    cached_sps: &mut Option<Vec<u8>>,
    cached_pps: &mut Option<Vec<u8>>,
) -> Vec<u8> {
    if annex_b.is_empty() {
        return annex_b;
    }

    let frame_nalu = |nalu: &[u8]| {
        let mut framed = Vec::with_capacity(4 + nalu.len());
        framed.extend_from_slice(&[0x00, 0x00, 0x00, 0x01]);
        framed.extend_from_slice(nalu);
        framed
    };

    let mut inband_sps = Vec::new();
    let mut inband_pps = Vec::new();
    let mut others = Vec::new();
    let mut has_idr = false;
    let mut saw_pps = false;
    let mut saw_non_param = false;
    let mut out_of_order = false;

    for nalu in zalo_proto::rtp::split_annex_b_nalus(&annex_b) {
        if nalu.is_empty() {
            continue;
        }
        match nalu[0] & 0x1f {
            7 => {
                if saw_pps || saw_non_param {
                    out_of_order = true;
                }
                *cached_sps = Some(frame_nalu(nalu));
                inband_sps.push(nalu);
            }
            8 => {
                if saw_non_param {
                    out_of_order = true;
                }
                saw_pps = true;
                *cached_pps = Some(frame_nalu(nalu));
                inband_pps.push(nalu);
            }
            5 => {
                has_idr = true;
                saw_non_param = true;
                others.push(nalu);
            }
            _ => {
                saw_non_param = true;
                others.push(nalu);
            }
        }
    }

    if !has_idr {
        return annex_b;
    }

    let need_sps = inband_sps.is_empty() && cached_sps.is_some();
    let need_pps = inband_pps.is_empty() && cached_pps.is_some();
    if !need_sps && !need_pps && !out_of_order {
        return annex_b;
    }

    let mut out = Vec::with_capacity(annex_b.len() + 64);
    if !inband_sps.is_empty() {
        for sps in inband_sps {
            out.extend_from_slice(&[0x00, 0x00, 0x00, 0x01]);
            out.extend_from_slice(sps);
        }
    } else if let Some(sps) = cached_sps.as_deref() {
        out.extend_from_slice(sps);
    }
    if !inband_pps.is_empty() {
        for pps in inband_pps {
            out.extend_from_slice(&[0x00, 0x00, 0x00, 0x01]);
            out.extend_from_slice(pps);
        }
    } else if let Some(pps) = cached_pps.as_deref() {
        out.extend_from_slice(pps);
    }
    for nalu in others {
        out.extend_from_slice(&[0x00, 0x00, 0x00, 0x01]);
        out.extend_from_slice(nalu);
    }
    out
}

struct DecoderOutputFormat {
    coded_w: u32,
    coded_h: u32,
    abs_stride: usize,
    crop: Option<(u32, u32, u32, u32)>,
    color_space: YuvColorSpace,
}

fn select_decoder_nv12_output_type(
    mft: &IMFTransform,
    out_stream_id: u32,
) -> anyhow::Result<DecoderOutputFormat> {
    let mut selected = false;
    for idx in 0..64u32 {
        let Ok(avail) = (unsafe { mft.GetOutputAvailableType(out_stream_id, idx) }) else {
            break;
        };
        let attrs: &IMFAttributes = (&avail).into();
        if unsafe { attrs.GetGUID(&MF_MT_SUBTYPE) }.ok() == Some(MFVideoFormat_NV12)
            && unsafe { mft.SetOutputType(out_stream_id, &avail, 0) }.is_ok()
        {
            selected = true;
            break;
        }
    }
    if !selected {
        return Err(anyhow::anyhow!(
            "Bộ giải mã H.264 không cung cấp định dạng đầu ra NV12"
        ));
    }

    let cur_type = unsafe { mft.GetOutputCurrentType(out_stream_id) }
        .map_err(|e| anyhow::anyhow!("Không đọc được định dạng đầu ra giải mã H.264: {e}"))?;
    let cur_attrs: &IMFAttributes = (&cur_type).into();
    let packed_size = unsafe { cur_attrs.GetUINT64(&MF_MT_FRAME_SIZE) }
        .map_err(|e| anyhow::anyhow!("Không lấy được kích thước khung hình giải mã H.264: {e}"))?;
    let coded_w = (packed_size >> 32) as u32;
    let coded_h = (packed_size & 0xFFFF_FFFF) as u32;
    if coded_w < 2 || coded_h < 2 {
        return Err(anyhow::anyhow!(
            "Kích thước khung hình giải mã H.264 không hợp lệ: {coded_w}x{coded_h}"
        ));
    }
    let default_stride = unsafe { cur_attrs.GetUINT32(&MF_MT_DEFAULT_STRIDE) }
        .map(|v| v as i32)
        .unwrap_or(coded_w as i32);
    let abs_stride = (default_stride.unsigned_abs() as usize).max(coded_w as usize);
    let crop = read_mf_video_area(cur_attrs).and_then(|(ax, ay, aw, ah)| {
        let cx = ax.min(coded_w - 1);
        let cy = ay.min(coded_h - 1);
        let cw = aw.min(coded_w - cx);
        let ch = ah.min(coded_h - cy);
        ((cx != 0 || cy != 0 || cw < coded_w || ch < coded_h) && cw > 0 && ch > 0)
            .then_some((cx, cy, cw, ch))
    });

    let color_space = read_mf_yuv_color_space(cur_attrs, coded_h);

    Ok(DecoderOutputFormat {
        coded_w,
        coded_h,
        abs_stride,
        crop,
        color_space,
    })
}

fn crop_decoded_rgba(
    rgba: Vec<u8>,
    coded_w: u32,
    crop: Option<(u32, u32, u32, u32)>,
    coded_h: u32,
) -> (u32, u32, Vec<u8>) {
    let Some((cx, cy, cw, ch)) = crop else {
        return (coded_w, coded_h, rgba);
    };
    let src_stride = (coded_w as usize) * 4;
    let dst_row_bytes = (cw as usize) * 4;
    let mut out = Vec::with_capacity(dst_row_bytes * (ch as usize));
    for row in 0..(ch as usize) {
        let start = (cy as usize + row) * src_stride + (cx as usize) * 4;
        if start + dst_row_bytes <= rgba.len() {
            out.extend_from_slice(&rgba[start..start + dst_row_bytes]);
        }
    }
    if out.len() == dst_row_bytes * (ch as usize) {
        (cw, ch, out)
    } else {
        (coded_w, coded_h, rgba)
    }
}

/// Real-time low-latency Media Foundation H.264 Annex-B decoder producing RGBA8 frames.
pub struct VoipH264Decoder {
    mft: IMFTransform,
    in_stream_id: u32,
    out_stream_id: u32,
    out_fmt: DecoderOutputFormat,
    out_info: MFT_OUTPUT_STREAM_INFO,
    next_pts_100ns: i64,
    _mf: MfSessionGuard,
    _mta: MtaGuard,
}

unsafe impl Send for VoipH264Decoder {}

impl VoipH264Decoder {
    /// Creates and starts a low-latency H.264 MFT decoder outputting RGBA8 frames via NV12.
    pub fn new() -> anyhow::Result<Self> {
        let mta = MtaGuard::acquire().map_err(|e| anyhow::anyhow!(e))?;
        let mf = MfSessionGuard::start().map_err(|e| anyhow::anyhow!(e))?;

        let mft: IMFTransform = unsafe {
            CoCreateInstance(&CLSID_MSH264DecoderMFT, None, CLSCTX_INPROC_SERVER)
        }
        .map_err(|e| anyhow::anyhow!("Không khởi tạo được bộ giải mã H.264 Media Foundation: {e}"))?;

        if let Ok(attrs) = unsafe { mft.GetAttributes() } {
            let _ = unsafe { attrs.SetUINT32(&MF_LOW_LATENCY, 1) };
        }
        if let Ok(codec_api) = mft.cast::<ICodecAPI>() {
            let low_lat_u32 = make_variant_u32(1);
            if unsafe { codec_api.SetValue(&CODECAPI_AVLowLatencyMode, &low_lat_u32.0) }.is_err() {
                let low_lat_bool = make_variant_bool(true);
                let _ = unsafe { codec_api.SetValue(&CODECAPI_AVLowLatencyMode, &low_lat_bool.0) };
            }
        }

        let (in_stream_id, out_stream_id) = resolve_mft_stream_ids(&mft);

        let in_type = unsafe { MFCreateMediaType() }
            .map_err(|e| anyhow::anyhow!("Không tạo được kiểu đầu vào H.264: {e}"))?;
        let in_attrs: &IMFAttributes = (&in_type).into();
        (|| -> windows::core::Result<()> {
            unsafe {
                in_attrs.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Video)?;
                in_attrs.SetGUID(&MF_MT_SUBTYPE, &MFVideoFormat_H264)?;
                in_attrs.SetUINT32(&MF_MT_INTERLACE_MODE, MFVideoInterlace_Progressive.0 as u32)?;
                in_attrs.SetUINT64(&MF_MT_FRAME_SIZE, pack_u32_pair(640, 480))?;
                in_attrs.SetUINT64(&MF_MT_FRAME_RATE, pack_u32_pair(30, 1))?;
                in_attrs.SetUINT64(&MF_MT_PIXEL_ASPECT_RATIO, pack_u32_pair(1, 1))?;
            }
            Ok(())
        })()
        .map_err(|e| anyhow::anyhow!("Lỗi cấu hình đầu vào giải mã H.264: {e}"))?;
        unsafe { mft.SetInputType(in_stream_id, &in_type, 0) }
            .map_err(|e| anyhow::anyhow!("Bộ giải mã H.264 không chấp nhận đầu vào H.264: {e}"))?;

        let out_fmt = select_decoder_nv12_output_type(&mft, out_stream_id)?;

        unsafe { mft.ProcessMessage(MFT_MESSAGE_NOTIFY_BEGIN_STREAMING, 0) }
            .map_err(|e| anyhow::anyhow!("Không khởi động luồng giải mã H.264: {e}"))?;
        unsafe { mft.ProcessMessage(MFT_MESSAGE_NOTIFY_START_OF_STREAM, 0) }
            .map_err(|e| anyhow::anyhow!("Không bắt đầu phiên giải mã H.264: {e}"))?;

        let out_info = unsafe { mft.GetOutputStreamInfo(out_stream_id) }.unwrap_or_default();

        Ok(Self {
            mft,
            in_stream_id,
            out_stream_id,
            out_fmt,
            out_info,
            next_pts_100ns: 0,
            _mf: mf,
            _mta: mta,
        })
    }

    /// Feeds one Annex-B H.264 access unit and returns the latest decoded `(width, height, rgba)` frame.
    pub fn decode_annex_b(
        &mut self,
        annex_b: &[u8],
    ) -> anyhow::Result<Option<(u32, u32, Vec<u8>)>> {
        self.decode_annex_b_with_pts(annex_b, None)
    }

    /// Feeds one Annex-B H.264 access unit with optional explicit 100ns presentation timestamp.
    pub fn decode_annex_b_with_pts(
        &mut self,
        annex_b: &[u8],
        pts_100ns: Option<i64>,
    ) -> anyhow::Result<Option<(u32, u32, Vec<u8>)>> {
        if annex_b.is_empty() {
            return Ok(None);
        }

        let pts = pts_100ns.unwrap_or_else(|| {
            let p = self.next_pts_100ns;
            self.next_pts_100ns = self.next_pts_100ns.saturating_add(333_333);
            p
        });
        let in_sample = create_mf_sample_from_bytes(annex_b, Some(pts), Some(333_333))?;

        let mut latest_rgba = None;
        let input_res = unsafe { self.mft.ProcessInput(self.in_stream_id, &in_sample, 0) };
        if let Err(err) = input_res {
            if err.code() == MF_E_NOTACCEPTING {
                self.drain_output(&mut latest_rgba)?;
                unsafe { self.mft.ProcessInput(self.in_stream_id, &in_sample, 0) }.map_err(
                    |e| anyhow::anyhow!("Bộ giải mã H.264 từ chối gói đầu vào: {e}"),
                )?;
            } else {
                return Err(anyhow::anyhow!("Lỗi nạp gói H.264 vào bộ giải mã: {err}"));
            }
        }

        self.drain_output(&mut latest_rgba)?;
        Ok(latest_rgba)
    }

    /// Flushes buffered reference frames and pending samples from the decoder MFT.
    pub fn flush(&mut self) {
        let _ = unsafe { self.mft.ProcessMessage(MFT_MESSAGE_COMMAND_FLUSH, 0) };
        let _ = unsafe { self.mft.ProcessMessage(MFT_MESSAGE_NOTIFY_START_OF_STREAM, 0) };
    }

    fn refresh_output_format(&mut self) -> anyhow::Result<()> {
        self.out_fmt = select_decoder_nv12_output_type(&self.mft, self.out_stream_id)?;
        self.out_info = unsafe { self.mft.GetOutputStreamInfo(self.out_stream_id) }
            .unwrap_or_default();
        Ok(())
    }

    fn drain_output(
        &mut self,
        latest_rgba: &mut Option<(u32, u32, Vec<u8>)>,
    ) -> anyhow::Result<()> {
        for _ in 0..32 {
            let provides_samples = mft_provides_output_samples(self.out_info);
            let min_nv12_bytes = (self.out_fmt.abs_stride as u32)
                .max(self.out_fmt.coded_w)
                .saturating_mul(self.out_fmt.coded_h)
                .saturating_mul(3)
                / 2;
            let sample_for_call = if provides_samples {
                None
            } else {
                Some(allocate_mft_output_sample(self.out_info.cbSize.max(min_nv12_bytes))?)
            };
            let mut out_buf = MftOutputBufferGuard(MFT_OUTPUT_DATA_BUFFER {
                dwStreamID: self.out_stream_id,
                pSample: std::mem::ManuallyDrop::new(sample_for_call),
                dwStatus: 0,
                pEvents: std::mem::ManuallyDrop::new(None),
            });
            let mut status = 0u32;
            let res = unsafe {
                self.mft.ProcessOutput(
                    0,
                    std::slice::from_mut(&mut out_buf.0),
                    &mut status,
                )
            };
            match res {
                Ok(()) => {
                    let format_changed =
                        (out_buf.0.dwStatus & MFT_OUTPUT_DATA_BUFFER_FORMAT_CHANGE.0 as u32) != 0;
                    if format_changed {
                        self.refresh_output_format()?;
                    }
                    let sample_opt = out_buf.0.pSample.take();
                    if let Some(sample) = sample_opt {
                        let coded_w = self.out_fmt.coded_w;
                        let coded_h = self.out_fmt.coded_h;
                        match read_mf_nv12_sample(
                            &sample,
                            coded_w,
                            coded_h,
                            self.out_fmt.abs_stride,
                        ) {
                            Ok((raw, stride, y_plane_height)) if !raw.is_empty() => {
                                match nv12_to_rgba_with_layout(
                                    &raw,
                                    coded_w,
                                    coded_h,
                                    stride,
                                    y_plane_height,
                                    self.out_fmt.color_space,
                                ) {
                                    Ok(rgba) => {
                                        let (out_w, out_h, out_rgba) = crop_decoded_rgba(
                                            rgba,
                                            coded_w,
                                            self.out_fmt.crop,
                                            coded_h,
                                        );
                                        *latest_rgba = Some((out_w, out_h, out_rgba));
                                    }
                                    Err(err) => {
                                        tracing::warn!(
                                            error = %err,
                                            coded_w,
                                            coded_h,
                                            stride,
                                            y_plane_height,
                                            raw_len = raw.len(),
                                            "VoipH264Decoder NV12-to-RGBA conversion failed"
                                        );
                                        return Err(anyhow::anyhow!(
                                            "Lỗi chuyển đổi khung hình giải mã H.264: {err}"
                                        ));
                                    }
                                }
                            }
                            Ok(_) => {}
                            Err(err) => {
                                tracing::warn!(
                                    error = %err,
                                    coded_w,
                                    coded_h,
                                    "VoipH264Decoder failed to read NV12 output sample"
                                );
                                return Err(anyhow::anyhow!(
                                    "Lỗi đọc khung hình giải mã H.264: {err}"
                                ));
                            }
                        }
                    }
                }
                Err(e) if e.code() == MF_E_TRANSFORM_NEED_MORE_INPUT => break,
                Err(e) if e.code() == MF_E_TRANSFORM_STREAM_CHANGE => {
                    self.refresh_output_format()?;
                }
                Err(e) => {
                    return Err(anyhow::anyhow!("Lỗi giải mã khung hình H.264: {e}"));
                }
            }
        }
        Ok(())
    }
}

impl Drop for VoipH264Decoder {
    fn drop(&mut self) {
        let _ = unsafe { self.mft.ProcessMessage(MFT_MESSAGE_NOTIFY_END_OF_STREAM, 0) };
        let _ = unsafe { self.mft.ProcessMessage(MFT_MESSAGE_NOTIFY_END_STREAMING, 0) };
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use image::ImageFormat;
    use rodio::Source;

    #[test]
    fn crop_rgba_and_encode_png_roundtrip() {
        let mut rgba = vec![0u8; 4 * 4 * 4];
        for y in 0..4u32 {
            for x in 0..4u32 {
                let idx = ((y * 4 + x) * 4) as usize;
                rgba[idx] = (x * 60) as u8;
                rgba[idx + 1] = (y * 60) as u8;
                rgba[idx + 2] = 180;
                rgba[idx + 3] = 255;
            }
        }
        let screen = CapturedScreen {
            width: 4,
            height: 4,
            origin_x: -1920,
            origin_y: 0,
            rgba,
        };

        let cropped = crop_rgba(&screen, 1, 2, 2, 2).expect("valid sub-region");
        assert_eq!(cropped.len(), 2 * 2 * 4);
        assert_eq!(&cropped[0..4], &[60, 120, 180, 255]);
        assert_eq!(&cropped[12..16], &[120, 180, 180, 255]);

        assert!(crop_rgba(&screen, 3, 0, 2, 2).is_none());
        assert!(crop_rgba(&screen, 0, 0, 0, 2).is_none());

        let png = encode_rgba_to_png(&cropped, 2, 2).expect("PNG encoding succeeds");
        assert!(png.starts_with(&[0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A]));
        let decoded = image::load_from_memory_with_format(&png, ImageFormat::Png)
            .expect("encoded PNG decodes cleanly")
            .to_rgba8();
        assert_eq!(decoded.dimensions(), (2, 2));
        assert_eq!(decoded.get_pixel(0, 0).0, [60, 120, 180, 255]);
        assert_eq!(decoded.get_pixel(1, 1).0, [120, 180, 180, 255]);
    }

    fn make_box(box_type: &[u8; 4], payload: &[u8]) -> Vec<u8> {
        let size = (8 + payload.len()) as u32;
        let mut out = Vec::with_capacity(size as usize);
        out.extend_from_slice(&size.to_be_bytes());
        out.extend_from_slice(box_type);
        out.extend_from_slice(payload);
        out
    }

    fn synthesize_minimal_mp4(timescale: u32, duration_units: u32, w: u32, h: u32) -> Vec<u8> {
        let mut mvhd_payload = vec![0u8; 96];
        mvhd_payload[0] = 0; // version 0
        mvhd_payload[12..16].copy_from_slice(&timescale.to_be_bytes());
        mvhd_payload[16..20].copy_from_slice(&duration_units.to_be_bytes());
        let mvhd = make_box(b"mvhd", &mvhd_payload);

        let mut tkhd_payload = vec![0u8; 84];
        tkhd_payload[0] = 0; // version 0
        tkhd_payload[76..80].copy_from_slice(&(w << 16).to_be_bytes());
        tkhd_payload[80..84].copy_from_slice(&(h << 16).to_be_bytes());
        let tkhd = make_box(b"tkhd", &tkhd_payload);
        let trak = make_box(b"trak", &tkhd);

        let mut moov_payload = Vec::new();
        moov_payload.extend_from_slice(&mvhd);
        moov_payload.extend_from_slice(&trak);
        let moov = make_box(b"moov", &moov_payload);

        let ftyp = make_box(b"ftyp", b"isom\0\0\x02\0isommp42");
        let mut mp4 = Vec::new();
        mp4.extend_from_slice(&ftyp);
        mp4.extend_from_slice(&moov);
        mp4
    }

    #[test]
    fn mp4_box_fallback_parses_mvhd_v0_v1_and_extracts_probe() {
        let mp4_v0 = synthesize_minimal_mp4(1000, 12_345, 1280, 720);
        let (dur_ms, dims) = parse_mp4_box_metadata(&mp4_v0).expect("MP4 v0 mvhd must parse");
        assert_eq!(dur_ms, 12_345);
        assert_eq!(dims, Some((1280, 720)));

        // Version 1 64-bit mvhd test
        let mut mvhd_v1 = vec![0u8; 108];
        mvhd_v1[0] = 1;
        mvhd_v1[20..24].copy_from_slice(&90_000u32.to_be_bytes());
        mvhd_v1[24..32].copy_from_slice(&(90_000u64 * 45).to_be_bytes());
        let moov_v1 = make_box(b"moov", &make_box(b"mvhd", &mvhd_v1));
        let (dur_v1, _) = parse_mp4_box_metadata(&moov_v1).expect("MP4 v1 mvhd must parse");
        assert_eq!(dur_v1, 45_000);

        // End-to-end extract_video_metadata_and_thumb fallback on minimal MP4 file without frames
        let tmp_mp4 = std::env::temp_dir().join(format!(
            "zalorust_test_probe_{}.mp4",
            std::process::id()
        ));
        std::fs::write(&tmp_mp4, &mp4_v0).expect("write temp mp4");
        let probe_res = extract_video_metadata_and_thumb(&tmp_mp4);
        let _ = std::fs::remove_file(&tmp_mp4);

        let probe = probe_res.expect("fallback should parse duration and emit clean JPEG");
        assert_eq!(probe.duration_ms, 12_345);
        assert_eq!(probe.width, 1280);
        assert_eq!(probe.height, 720);
        assert!(probe.thumb_jpeg.starts_with(&[0xFF, 0xD8]));
        let thumb_img = image::load_from_memory_with_format(&probe.thumb_jpeg, ImageFormat::Jpeg)
            .expect("fallback JPEG must decode");
        assert!(thumb_img.width() <= 640 && thumb_img.height() <= 640);
    }

    #[test]
    fn mf_aac_m4a_and_wav_fallback_encoders_produce_playable_audio() {
        let mut pcm = Vec::with_capacity(16_000);
        for i in 0..16_000usize {
            let phase = (i as f32 / 16_000.0) * 440.0 * std::f32::consts::TAU;
            pcm.push((phase.sin() * 12_000.0) as i16);
        }

        let wav = encode_pcm_to_wav(&pcm, 16_000);
        assert!(wav.starts_with(b"RIFF"));
        assert_eq!(&wav[8..12], b"WAVE");

        // On Windows desktop with Media Foundation AAC encoder, verify real .m4a creation.
        if let Ok(m4a) = encode_pcm_to_m4a(&pcm, 16_000) {
            assert!(m4a.len() > 128);
            assert_eq!(&m4a[4..8], b"ftyp");
            let dec = crate::audio::decode_voice_bytes(m4a.clone())
                .expect("encoded M4A should decode via decode_voice_bytes");
            assert!(dec.total_duration().is_some());
            let peaks = crate::audio::extract_audio_waveform_peaks(&m4a, 24)
                .expect("encoded M4A should yield waveform peaks");
            assert_eq!(peaks.len(), 24);
        }
    }

    #[test]
    fn mf_audio_decoder_decodes_real_wav_and_m4a_bytes() {
        assert!(decode_audio_via_media_foundation(&[], "wav").is_err());
        assert!(decode_audio_via_media_foundation(b"not-valid-audio", "m4a").is_err());

        let mut pcm = Vec::with_capacity(16_000);
        for i in 0..16_000usize {
            let phase = (i as f32 / 16_000.0) * 440.0 * std::f32::consts::TAU;
            pcm.push((phase.sin() * 12_000.0) as i16);
        }

        let wav = encode_pcm_to_wav(&pcm, 16_000);
        let (wav_samples, wav_sr, wav_ch) =
            decode_audio_via_media_foundation(&wav, "wav").expect("MF must decode real WAV bytes");
        assert_eq!(wav_sr, 16_000);
        assert_eq!(wav_ch, 1);
        assert!(wav_samples.len() >= 15_500);
        let wav_peak = wav_samples.iter().fold(0.0_f32, |acc, &s| {
            assert!(s.is_finite());
            acc.max(s.abs())
        });
        assert!(wav_peak > 0.1, "expected audible WAV peak, got {wav_peak}");

        if let Ok(m4a) = encode_pcm_to_m4a(&pcm, 16_000) {
            let (m4a_samples, m4a_sr, m4a_ch) = decode_audio_via_media_foundation(&m4a, "m4a")
                .expect("MF must decode real M4A bytes");
            assert_eq!(m4a_sr, AAC_TARGET_SAMPLE_RATE);
            assert!(m4a_ch >= 1);
            assert!(m4a_samples.len() >= 30_000);
            let m4a_peak = m4a_samples.iter().fold(0.0_f32, |acc, &s| {
                assert!(s.is_finite());
                acc.max(s.abs())
            });
            assert!(m4a_peak > 0.1, "expected audible M4A peak, got {m4a_peak}");
        }
    }

    #[test]
    fn screen_capture_and_video_missing_path_behave_cleanly() {
        let missing = Path::new("C:\\nonexistent_zalorust_video_999.mp4");
        assert!(extract_video_metadata_and_thumb(missing).is_err());
        assert!(extract_video_first_frame_jpeg(missing).is_none());

        // Read-only registry check must not panic.
        let _ = is_auto_start_enabled();

        if let Ok(screen) = capture_virtual_screen_rgba() {
            assert!(screen.width > 0 && screen.height > 0);
            assert_eq!(
                screen.rgba.len(),
                (screen.width as usize) * (screen.height as usize) * 4
            );
            let sub = crop_rgba(&screen, 0, 0, screen.width.min(32), screen.height.min(32))
                .expect("crop top-left of screen");
            let png = encode_rgba_to_png(&sub, screen.width.min(32), screen.height.min(32))
                .expect("encode screen crop to PNG");
            assert!(png.starts_with(&[0x89, b'P', b'N', b'G']));
        }
    }

    #[test]
    fn voice_recorder_timing_and_max_sample_cap_exclude_pauses() {
        let mut timing = RecorderTiming {
            accumulated_active_ms: 1_200,
            active_segment_started: None,
        };
        assert_eq!(timing.elapsed_ms(), 1_200);
        timing.pause();
        assert_eq!(timing.elapsed_ms(), 1_200);
        timing.resume();
        std::thread::sleep(std::time::Duration::from_millis(25));
        assert!(timing.elapsed_ms() >= 1_215);
        timing.freeze_at_max();
        assert_eq!(timing.elapsed_ms(), MAX_RECORD_DURATION_MS);
        timing.resume();
        assert!(timing.active_segment_started.is_none());

        let mut dst = vec![100i16; MAX_RECORD_SAMPLES - 3];
        let incoming: Vec<u8> = [10i16, 20, 30, 40, 50]
            .into_iter()
            .flat_map(i16::to_le_bytes)
            .collect();
        let (added, capped) = append_pcm_bytes_capped(&mut dst, &incoming, MAX_RECORD_SAMPLES);
        assert_eq!(added, 3);
        assert!(capped);
        assert_eq!(dst.len(), MAX_RECORD_SAMPLES);
        assert_eq!(&dst[MAX_RECORD_SAMPLES - 3..], &[10, 20, 30]);

        let (added_more, capped_more) =
            append_pcm_bytes_capped(&mut dst, &incoming, MAX_RECORD_SAMPLES);
        assert_eq!(added_more, 0);
        assert!(capped_more);
        assert_eq!(dst.len(), MAX_RECORD_SAMPLES);

        let preview_wav = encode_pcm_to_wav(&[0i16, 4000, -4000, 1000], RECORD_SAMPLE_RATE);
        let decoded = crate::audio::decode_voice_bytes(preview_wav)
            .expect("preview WAV bytes must decode cleanly");
        assert!(decoded.total_duration().is_some());
    }

    #[test]
    fn extract_video_first_frame_jpeg_returns_valid_jpeg_from_mp4_probe() {
        let mp4_v0 = synthesize_minimal_mp4(1000, 5_000, 640, 360);
        let tmp_mp4 = std::env::temp_dir().join(format!(
            "zalorust_test_thumb_{}.mp4",
            std::process::id()
        ));
        std::fs::write(&tmp_mp4, &mp4_v0).expect("write temp mp4");
        let thumb = extract_video_first_frame_jpeg(&tmp_mp4);
        let _ = std::fs::remove_file(&tmp_mp4);

        let jpeg = thumb.expect("video thumbnail helper must return JPEG bytes");
        assert!(jpeg.starts_with(&[0xFF, 0xD8]));
    }

    #[test]
    fn direct2d_color_emoji_rasterizer_renders_chromatic_rgba_pixels() {
        let (w, h, rgba) =
            rasterize_color_emoji_rgba("😀", 48).expect("Segoe UI Emoji color rasterization");
        assert_eq!((w, h), (48, 48));
        assert_eq!(rgba.len(), 48 * 48 * 4);

        let mut visible_count = 0usize;
        let mut chromatic_count = 0usize;
        for px in rgba.as_chunks::<4>().0 {
            if px[3] > 20 {
                visible_count += 1;
                if px[0] != px[2] || px[0] != px[1] {
                    chromatic_count += 1;
                }
            }
        }
        assert!(visible_count > 100, "expected visible emoji pixels, got {visible_count}");
        assert!(
            chromatic_count > 50,
            "expected chromatic color-font pixels (r != b / r != g), got {chromatic_count}"
        );
        assert!(rasterize_color_emoji_rgba("   ", 32).is_none());
        assert!(rasterize_color_emoji_rgba("😀", 0).is_none());
    }

    #[test]
    fn qr_decoder_decodes_rgba_and_png_bytes_including_transparent_and_inverted() {
        let payload = "https://zalo.me/g/zalorust_wave1_test";
        let code = qrcode::QrCode::new(payload.as_bytes()).expect("encode qr");
        let mod_w = code.width();
        let colors = code.to_colors();
        let quiet = 4usize;
        let scale = 6usize;
        let grid_w = mod_w + quiet * 2;
        let w = (grid_w * scale) as u32;
        let h = w;

        let mut luma = vec![255u8; (w * h) as usize];
        for my in 0..mod_w {
            for mx in 0..mod_w {
                if colors[my * mod_w + mx] == qrcode::Color::Dark {
                    let px0 = (mx + quiet) * scale;
                    let py0 = (my + quiet) * scale;
                    for dy in 0..scale {
                        for dx in 0..scale {
                            luma[(py0 + dy) * (w as usize) + (px0 + dx)] = 0;
                        }
                    }
                }
            }
        }

        // Standard RGBA QR
        let mut rgba = Vec::with_capacity((w * h * 4) as usize);
        for &v in &luma {
            rgba.extend_from_slice(&[v, v, v, 255]);
        }
        assert_eq!(decode_qr_from_rgba(w, h, &rgba).as_deref(), Some(payload));

        // Encoded PNG bytes
        let png = encode_rgba_to_png(&rgba, w, h).expect("encode qr png");
        assert_eq!(decode_qr_from_image_bytes(&png).as_deref(), Some(payload));

        // Transparent white background + opaque black modules
        let mut alpha_rgba = Vec::with_capacity((w * h * 4) as usize);
        for &v in &luma {
            if v < 128 {
                alpha_rgba.extend_from_slice(&[0, 0, 0, 255]);
            } else {
                alpha_rgba.extend_from_slice(&[0, 0, 0, 0]);
            }
        }
        assert_eq!(decode_qr_from_rgba(w, h, &alpha_rgba).as_deref(), Some(payload));

        // Inverted light-on-dark QR
        let mut inv_rgba = Vec::with_capacity((w * h * 4) as usize);
        for &v in &luma {
            let iv = 255 - v;
            inv_rgba.extend_from_slice(&[iv, iv, iv, 255]);
        }
        assert_eq!(decode_qr_from_rgba(w, h, &inv_rgba).as_deref(), Some(payload));

        assert!(decode_qr_from_image_bytes(&[]).is_none());
        assert!(decode_qr_from_rgba(0, 10, &[]).is_none());
    }

    #[test]
    fn audio_input_device_list_and_video_decoder_missing_path_behave_cleanly() {
        let devices = list_audio_input_devices();
        for (id, name) in &devices {
            assert!(!name.trim().is_empty(), "device {id} should have a non-empty name");
        }
        let missing = Path::new("C:\\nonexistent_zalorust_player_999.mp4");
        assert!(VideoPlayerDecoder::open(missing).is_err());
        assert!(extract_video_audio_wav(missing).is_none());
    }

    #[test]
    fn pdf_renderer_handles_missing_empty_and_corrupt_files_cleanly() {
        let missing = Path::new("C:\\nonexistent_zalorust_document_999.pdf");
        assert!(render_pdf_page_rgba(missing, 0, 800).is_err());

        let empty_pdf = make_unique_temp_path("zalorust_empty_pdf", "pdf");
        let _empty_guard = TempFileGuard(empty_pdf.clone());
        std::fs::write(&empty_pdf, b"").expect("write empty temp pdf");
        assert!(render_pdf_page_rgba(&empty_pdf, 0, 800).is_err());

        let corrupt_pdf = make_unique_temp_path("zalorust_corrupt_pdf", "pdf");
        let _corrupt_guard = TempFileGuard(corrupt_pdf.clone());
        std::fs::write(&corrupt_pdf, b"%PDF-1.4\nnot-a-valid-pdf-stream-%%%")
            .expect("write corrupt temp pdf");
        assert!(render_pdf_page_rgba(&corrupt_pdf, 0, 800).is_err());
    }

    #[test]
    fn webcam_device_enumeration_and_invalid_index_behave_cleanly() {
        let devices = list_video_capture_devices();
        for (expected_idx, dev) in devices.iter().enumerate() {
            assert_eq!(dev.index, expected_idx);
            assert!(
                !dev.name.trim().is_empty(),
                "webcam {} should have a non-empty name",
                dev.index
            );
        }
        let invalid_idx = devices.len().saturating_add(999);
        assert!(WebcamCaptureSession::start(invalid_idx).is_err());
    }

    #[test]
    fn nv12_and_yuy2_color_conversions_match_bt601() {
        // 2x2 black in NV12: Y=16, U=128, V=128
        let nv12_black = [16u8, 16, 16, 16, 128, 128];
        let rgba_black = nv12_to_rgba(&nv12_black, 2, 2, 2, YuvColorSpace::Bt601Limited).expect("valid 2x2 nv12 black");
        assert_eq!(rgba_black, [0, 0, 0, 255].repeat(4));

        // 2x2 white with padded stride=4: Y=235, U=128, V=128
        let nv12_white_padded = [
            235u8, 235, 0, 0, // Y row 0
            235, 235, 0, 0, // Y row 1
            128, 128, 0, 0, // UV row 0
        ];
        let rgba_white =
            nv12_to_rgba(&nv12_white_padded, 2, 2, 4, YuvColorSpace::Bt601Limited).expect("valid padded nv12 white");
        assert_eq!(rgba_white, [255, 255, 255, 255].repeat(4));

        // 2x2 pure red in NV12: Y=81, U=90, V=240
        let nv12_red = [81u8, 81, 81, 81, 90, 240];
        let rgba_red = nv12_to_rgba(&nv12_red, 2, 2, 2, YuvColorSpace::Bt601Limited).expect("valid 2x2 nv12 red");
        for px in rgba_red.as_chunks::<4>().0 {
            assert!(px[0] >= 250 && px[1] <= 5 && px[2] <= 5 && px[3] == 255);
        }

        // 2x2 YUY2 with padded stride=8: row 0 black, row 1 blue (Y=41, U=240, V=110)
        let yuy2_padded = [
            16u8, 128, 16, 128, 0, 0, 0, 0, // row 0
            41, 240, 41, 110, 0, 0, 0, 0, // row 1
        ];
        let rgba_yuy2 = yuy2_to_rgba(&yuy2_padded, 2, 2, 8, YuvColorSpace::Bt601Limited).expect("valid padded yuy2");
        assert_eq!(&rgba_yuy2[0..8], &[0, 0, 0, 255, 0, 0, 0, 255]);
        for px in rgba_yuy2[8..16].as_chunks::<4>().0 {
            assert!(px[0] <= 5 && px[1] <= 5 && px[2] >= 250 && px[3] == 255);
        }

        // RGBA -> NV12 -> RGBA roundtrip on 4x4 green
        let src_green = [0u8, 255, 0, 255].repeat(16);
        let nv12_green = rgba_to_nv12(&src_green, 4, 4).expect("4x4 rgba->nv12");
        assert_eq!(nv12_green.len(), 24);
        let rt_green = nv12_to_rgba(&nv12_green, 4, 4, 4, YuvColorSpace::Bt601Limited).expect("4x4 nv12->rgba");
        for px in rt_green.as_chunks::<4>().0 {
            assert!(px[0] <= 5 && px[1] >= 250 && px[2] <= 5 && px[3] == 255);
        }

        // Invalid / short buffer checks
        assert!(nv12_to_rgba(&[], 2, 2, 2, YuvColorSpace::Bt601Limited).is_err());
        assert!(nv12_to_rgba(&nv12_black[..4], 2, 2, 2, YuvColorSpace::Bt601Limited).is_err());
        assert!(yuy2_to_rgba(&[0u8; 4], 2, 2, 4, YuvColorSpace::Bt601Limited).is_err());
        assert!(rgba_to_nv12(&[0u8; 16], 3, 2).is_err());
    }

    #[test]
    fn direct2d_vietnamese_text_rasterizer_renders_crisp_opaque_rgba_pixels() {
        let (w, h, px) = rasterize_text_rgba("Tiếng Việt có dấu", 24.0, [255, 255, 255, 255], 400)
            .expect("Direct2D Vietnamese text rasterization must succeed");
        assert!(w > 40 && w <= 420);
        assert!(h >= 24);
        assert_eq!(px.len(), (w as usize) * (h as usize) * 4);

        let opaque_white_count = px
            .as_chunks::<4>()
            .0
            .iter()
            .filter(|p| p[3] == 255 && p[0] > 200 && p[1] > 200 && p[2] > 200)
            .count();
        assert!(
            opaque_white_count > 50,
            "expected non-zero opaque white text pixels, got {opaque_white_count}"
        );

        let (dw, dh, dpx) =
            rasterize_text_rgba("Ắ Ệ ỳ", 28.0, [30, 180, 90, 255], 300)
                .expect("stacked Vietnamese diacritics must rasterize cleanly");
        assert!(dw > 0 && dh >= 28);
        assert!(dpx.as_chunks::<4>().0.iter().any(|p| p[3] > 200));

        assert!(rasterize_text_rgba("   ", 24.0, [255, 255, 255, 255], 400).is_none());
        assert!(rasterize_text_rgba("abc", 24.0, [255, 255, 255, 0], 400).is_none());
    }

    #[test]
    fn direct2d_bold_centered_text_rasterizer_tightly_crops_wide_layout() {
        let (w, h, px) = rasterize_bold_text_rgba("OK", 32.0, [255, 255, 255, 255], 500)
            .expect("bold centered text rasterization must succeed");
        assert!(
            w > 20 && w < 120,
            "centered short text must stay tightly cropped regardless of max_width=500, got w={w}"
        );
        assert!(h >= 32);
        assert_eq!(px.len(), (w as usize) * (h as usize) * 4);

        let opaque_white_count = px
            .as_chunks::<4>()
            .0
            .iter()
            .filter(|p| p[3] == 255 && p[0] > 200 && p[1] > 200 && p[2] > 200)
            .count();
        assert!(
            opaque_white_count > 50,
            "expected opaque bold text pixels, got {opaque_white_count}"
        );

        let (mw, mh, mpx) = rasterize_bold_text_rgba(
            "Dòng một dài\nẮ Ệ",
            28.0,
            [255, 240, 120, 255],
            420,
        )
        .expect("multi-line centered Vietnamese bold text must rasterize");
        assert!(mw > 40 && mw < 350);
        assert!(mh >= 56);
        assert!(mpx.as_chunks::<4>().0.iter().any(|p| p[3] > 200));

        assert!(rasterize_bold_text_rgba("  \t ", 32.0, [255, 255, 255, 255], 400).is_none());
        assert!(rasterize_bold_text_rgba("OK", 32.0, [255, 255, 255, 0], 400).is_none());
    }

    #[test]
    fn thread_local_d2d_factories_reuse_across_calls_and_respect_sta_and_mta_lifetimes() {
        use windows::core::Interface;

        fn run_reuse_checks(expected_should_uninit: bool) {
            D2D_FACTORIES.with(|cell| {
                assert!(cell.borrow().is_none());
            });

            let (ew, eh, epx) =
                rasterize_color_emoji_rgba("😀", 32).expect("emoji rasterization succeeds");
            assert_eq!((ew, eh), (32, 32));
            assert_eq!(epx.len(), 32 * 32 * 4);

            let first_ptrs = D2D_FACTORIES.with(|cell| {
                let guard = cell.borrow();
                let factories = guard.as_ref().expect("factories initialized in TLS");
                assert_eq!(factories._com.should_uninit, expected_should_uninit);
                (
                    factories.wic.as_raw(),
                    factories.d2d.as_raw(),
                    factories.dwrite.as_raw(),
                )
            });

            let (tw, th, tpx) = rasterize_text_rgba("Xin chào", 20.0, [255, 255, 255, 255], 300)
                .expect("text rasterization succeeds");
            assert!(tw > 0 && th >= 20);
            assert_eq!(tpx.len(), (tw as usize) * (th as usize) * 4);

            let second_ptrs = D2D_FACTORIES.with(|cell| {
                let guard = cell.borrow();
                let factories = guard.as_ref().expect("factories retained in TLS");
                (
                    factories.wic.as_raw(),
                    factories.d2d.as_raw(),
                    factories.dwrite.as_raw(),
                )
            });
            assert_eq!(first_ptrs, second_ptrs);
        }

        // Pre-initialized STA thread (matches UI/OLE thread): ComGuard takes an STA ref
        // so COM stays alive even after the caller calls CoUninitialize().
        std::thread::spawn(|| {
            let hr = unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED) };
            assert!(hr == S_OK || hr == S_FALSE);
            run_reuse_checks(true);
            unsafe { CoUninitialize() };
        })
        .join()
        .expect("STA D2D factory reuse thread panicked");

        // Fresh thread (MTA): ComGuard initializes MTA and cleans up after factories drop.
        std::thread::spawn(|| {
            run_reuse_checks(true);
        })
        .join()
        .expect("MTA D2D factory reuse thread panicked");
    }

    #[test]
    fn windows_ocr_rejects_invalid_buffers_and_handles_blank_rgba() {
        assert!(recognize_text_from_rgba_windows(&[], 0, 0).is_err());
        assert!(recognize_text_from_rgba_windows(&[0u8; 16], 0, 2).is_err());
        assert!(recognize_text_from_rgba_windows(&[0u8; 12], 2, 2).is_err());
        assert!(recognize_text_from_image_file(Path::new("C:\\nonexistent_zalorust_ocr_999.png")).is_err());

        let blank = vec![255u8; 64 * 64 * 4];
        match recognize_text_from_rgba_windows(&blank, 64, 64) {
            Ok(text) => assert!(text.trim().is_empty()),
            Err(err) => {
                let msg = err.to_string();
                assert!(
                    msg.contains("OCR"),
                    "unexpected OCR error on blank RGBA image: {msg}"
                );
            }
        }
    }

    #[test]
    fn resample_pcm_linear_handles_edge_cases_upsampling_and_downsampling() {
        assert!(resample_pcm_linear(&[], 16_000, 44_100).is_empty());
        assert!(resample_pcm_linear(&[100, 200], 0, 44_100).is_empty());
        assert!(resample_pcm_linear(&[100, 200], 16_000, 0).is_empty());

        let src = vec![-1000i16, 0, 1000, 2000];
        assert_eq!(resample_pcm_linear(&src, 16_000, 16_000), src);

        let up = resample_pcm_linear(&[0i16; 160], 16_000, 44_100);
        assert_eq!(up.len(), 441);

        let ramp: Vec<i16> = (0..100).map(|i| i * 100).collect();
        let down = resample_pcm_linear(&ramp, 48_000, 24_000);
        assert_eq!(down.len(), 50);
        assert_eq!(down[0], 0);
        assert_eq!(down[1], 200);
        assert_eq!(down[49], 9800);
    }

    #[test]
    fn print_file_windows_rejects_missing_file() {
        let missing = Path::new("C:\\nonexistent_zalorust_print_999.pdf");
        assert!(print_file_windows(missing).is_err());
    }

    #[test]
    fn voice_dsp_noise_gate_and_agc_process_cleanly() {
        let frame_rms = |samples: &[i16]| -> f32 {
            let sum_sq: f64 = samples
                .iter()
                .map(|&s| {
                    let norm = f64::from(s) / 32_768.0;
                    norm * norm
                })
                .sum();
            (sum_sq / samples.len().max(1) as f64).sqrt() as f32
        };

        // 1. Quiet hum with DC offset is attenuated when noise_gate is enabled.
        let mut gate_state = VoiceDspState::default();
        let gate_cfg = VoiceDspConfig {
            noise_gate: true,
            auto_gain: false,
        };
        let mut hum_frame: Vec<i16> = (0..800)
            .map(|i| {
                let phase = (i as f32 / RECORD_SAMPLE_RATE as f32) * 120.0 * std::f32::consts::TAU;
                ((0.005 * phase.sin() + 0.04) * 32_768.0) as i16
            })
            .collect();
        let mut ac_only_hum: Vec<i16> = (0..800)
            .map(|i| {
                let phase = (i as f32 / RECORD_SAMPLE_RATE as f32) * 120.0 * std::f32::consts::TAU;
                (0.005 * phase.sin() * 32_768.0) as i16
            })
            .collect();
        let raw_hum_rms = frame_rms(&ac_only_hum);
        // Settle DC blocker across a few frames.
        for _ in 0..8 {
            let mut f = hum_frame.clone();
            process_voice_frame_dsp(&mut f, &mut gate_state, gate_cfg);
        }
        process_voice_frame_dsp(&mut hum_frame, &mut gate_state, gate_cfg);
        let gated_hum_rms = frame_rms(&hum_frame);
        assert!(
            gated_hum_rms < raw_hum_rms * 0.2,
            "expected noise gate to attenuate quiet hum ({gated_hum_rms} vs {raw_hum_rms})"
        );
        // Baseline without gate removes DC offset without attenuating AC hum.
        let mut passthrough_state = VoiceDspState::default();
        for _ in 0..8 {
            let mut f = ac_only_hum.clone();
            process_voice_frame_dsp(&mut f, &mut passthrough_state, VoiceDspConfig::default());
        }
        process_voice_frame_dsp(&mut ac_only_hum, &mut passthrough_state, VoiceDspConfig::default());
        assert!(frame_rms(&ac_only_hum) > raw_hum_rms * 0.85);

        // 2. Low-level speech signal is boosted toward target RMS without clipping when auto_gain is enabled.
        let mut agc_state = VoiceDspState::default();
        let agc_cfg = VoiceDspConfig {
            noise_gate: false,
            auto_gain: true,
        };
        let low_template: Vec<i16> = (0..800)
            .map(|i| {
                let phase = (i as f32 / RECORD_SAMPLE_RATE as f32) * 440.0 * std::f32::consts::TAU;
                (0.03 * phase.sin() * 32_768.0) as i16
            })
            .collect();
        let input_low_rms = frame_rms(&low_template);
        let mut boosted_frame = low_template.clone();
        for _ in 0..12 {
            boosted_frame = low_template.clone();
            process_voice_frame_dsp(&mut boosted_frame, &mut agc_state, agc_cfg);
        }
        let output_boosted_rms = frame_rms(&boosted_frame);
        assert!(
            output_boosted_rms > input_low_rms * 2.5,
            "expected AGC to boost low signal ({output_boosted_rms} vs {input_low_rms})"
        );
        assert!(
            boosted_frame.iter().all(|&s| s > i16::MIN && s < i16::MAX),
            "boosted low signal must stay well inside i16 bounds"
        );

        // Sudden loud transient while AGC gain is high must soft-limit cleanly without wrap/clipping.
        let mut loud_burst: Vec<i16> = (0..800)
            .map(|i| {
                let phase = (i as f32 / RECORD_SAMPLE_RATE as f32) * 440.0 * std::f32::consts::TAU;
                (0.95 * phase.sin() * 32_767.0) as i16
            })
            .collect();
        process_voice_frame_dsp(&mut loud_burst, &mut agc_state, agc_cfg);
        assert!(loud_burst[9] > 28_000, "positive peak should saturate cleanly without wrapping");
        assert!(loud_burst[27] < -28_000, "negative peak should saturate cleanly without wrapping");
    }

    #[test]
    fn webcam_recording_state_enforces_duration_and_byte_caps() {
        let mut state = WebcamRecordingState {
            active: true,
            started_at: Some(Instant::now()),
            total_bytes: 0,
            frames: Vec::new(),
            audio_recorder: None,
            completed_pcm_44k: None,
        };

        assert!(state.append_frame_or_check_cap(100, 2, 2, vec![16; 6]).is_ok());
        assert_eq!(state.frames.len(), 1);
        assert_eq!(state.total_bytes, 6);

        // Exceeding MAX_WEBCAM_RECORD_DURATION_MS triggers cap without buffering extra frame.
        assert!(
            state
                .append_frame_or_check_cap(MAX_WEBCAM_RECORD_DURATION_MS + 1, 2, 2, vec![16; 6])
                .is_err()
        );
        assert_eq!(state.frames.len(), 1);

        // Exceeding MAX_WEBCAM_RECORD_BYTES triggers cap cleanly without overflow.
        state.total_bytes = MAX_WEBCAM_RECORD_BYTES - 4;
        assert!(state.append_frame_or_check_cap(200, 2, 2, vec![16; 6]).is_err());
        assert_eq!(state.frames.len(), 1);
    }

    #[test]
    fn rotate_rgba_cw_preserves_pixels_for_all_quarter_turns() {
        let a = [10u8, 0, 0, 255];
        let b = [20u8, 0, 0, 255];
        let c = [30u8, 0, 0, 255];
        let d = [40u8, 0, 0, 255];
        let e = [50u8, 0, 0, 255];
        let f = [60u8, 0, 0, 255];
        let src: Vec<u8> = [a, b, c, d, e, f].into_iter().flatten().collect();

        assert_eq!(rotate_rgba_cw(&src, 2, 3, 0), (2, 3, src.clone()));
        assert_eq!(
            rotate_rgba_cw(&src, 2, 3, 90),
            (3, 2, [e, c, a, f, d, b].into_iter().flatten().collect())
        );
        assert_eq!(
            rotate_rgba_cw(&src, 2, 3, 180),
            (2, 3, [f, e, d, c, b, a].into_iter().flatten().collect())
        );
        assert_eq!(
            rotate_rgba_cw(&src, 2, 3, 270),
            (3, 2, [b, d, f, a, c, e].into_iter().flatten().collect())
        );
    }

    #[test]
    fn mp4_tkhd_rotation_and_vide_track_metadata() {
        let mut mvhd_payload = vec![0u8; 96];
        mvhd_payload[0] = 0;
        mvhd_payload[12..16].copy_from_slice(&1000u32.to_be_bytes());
        mvhd_payload[16..20].copy_from_slice(&5000u32.to_be_bytes());
        let mvhd = make_box(b"mvhd", &mvhd_payload);

        let soun_tkhd = make_box(b"tkhd", &[0u8; 84]);
        let mut soun_hdlr_payload = vec![0u8; 24];
        soun_hdlr_payload[8..12].copy_from_slice(b"soun");
        let soun_mdia = make_box(b"mdia", &make_box(b"hdlr", &soun_hdlr_payload));
        let mut soun_trak_payload = Vec::new();
        soun_trak_payload.extend_from_slice(&soun_tkhd);
        soun_trak_payload.extend_from_slice(&soun_mdia);
        let soun_trak = make_box(b"trak", &soun_trak_payload);

        let mut vide_tkhd_payload = vec![0u8; 84];
        vide_tkhd_payload[0] = 0;
        // 90 deg CW rotation matrix: a=0, b=+1<<16, c=-1<<16, d=0
        vide_tkhd_payload[40..44].copy_from_slice(&0i32.to_be_bytes());
        vide_tkhd_payload[44..48].copy_from_slice(&(1i32 << 16).to_be_bytes());
        vide_tkhd_payload[52..56].copy_from_slice(&(-(1i32 << 16)).to_be_bytes());
        vide_tkhd_payload[56..60].copy_from_slice(&0i32.to_be_bytes());
        vide_tkhd_payload[76..80].copy_from_slice(&(1920u32 << 16).to_be_bytes());
        vide_tkhd_payload[80..84].copy_from_slice(&(1080u32 << 16).to_be_bytes());
        let vide_tkhd = make_box(b"tkhd", &vide_tkhd_payload);

        let mut vide_hdlr_payload = vec![0u8; 24];
        vide_hdlr_payload[8..12].copy_from_slice(b"vide");
        let vide_mdia = make_box(b"mdia", &make_box(b"hdlr", &vide_hdlr_payload));
        let mut vide_trak_payload = Vec::new();
        vide_trak_payload.extend_from_slice(&vide_tkhd);
        vide_trak_payload.extend_from_slice(&vide_mdia);
        let vide_trak = make_box(b"trak", &vide_trak_payload);

        let mut moov_payload = Vec::new();
        moov_payload.extend_from_slice(&mvhd);
        moov_payload.extend_from_slice(&soun_trak);
        moov_payload.extend_from_slice(&vide_trak);
        let moov = make_box(b"moov", &moov_payload);

        let ftyp = make_box(b"ftyp", b"isom\0\0\x02\0isommp42");
        let free_box = make_box(b"free", &[0u8; 64]);
        let mut mp4 = Vec::new();
        mp4.extend_from_slice(&ftyp);
        mp4.extend_from_slice(&free_box);
        mp4.extend_from_slice(&moov);

        assert_eq!(parse_mp4_box_metadata(&mp4), Some((5000, Some((1080, 1920)))));
        assert_eq!(parse_mp4_video_rotation_cw(&mp4), Some(90));

        let tmp_mp4 = std::env::temp_dir().join(format!(
            "zalorust_test_rot_{}.mp4",
            std::process::id()
        ));
        std::fs::write(&tmp_mp4, &mp4).expect("write rotated test mp4");
        let file_rot = read_mp4_video_rotation_cw_from_file(&tmp_mp4);
        let _ = std::fs::remove_file(&tmp_mp4);
        assert_eq!(file_rot, 90);
    }

    #[test]
    fn video_frame_metrics_display_dimensions_handles_aperture_par_rotation_and_cap() {
        let base = VideoFrameMetrics {
            coded_w: 1920,
            coded_h: 1088,
            crop_x: 0,
            crop_y: 0,
            crop_w: 1920,
            crop_h: 1080,
            par_num: 1,
            par_den: 1,
            rotation_cw: 0,
            abs_stride: 1920 * 4,
            is_bottom_up: false,
        };
        assert_eq!(base.display_dimensions(), (1920, 1080));

        let non_square_par = VideoFrameMetrics {
            coded_w: 1440,
            coded_h: 1080,
            crop_w: 1440,
            crop_h: 1080,
            par_num: 4,
            par_den: 3,
            ..base
        };
        assert_eq!(non_square_par.display_dimensions(), (1920, 1080));

        let rotated = VideoFrameMetrics {
            rotation_cw: 90,
            ..base
        };
        assert_eq!(rotated.display_dimensions(), (1080, 1920));

        let uhd_4k_rotated = VideoFrameMetrics {
            coded_w: 3840,
            coded_h: 2160,
            crop_w: 3840,
            crop_h: 2160,
            rotation_cw: 270,
            abs_stride: 3840 * 4,
            ..base
        };
        assert_eq!(uhd_4k_rotated.display_dimensions(), (1080, 1920));
    }

    #[test]
    fn voip_nv12_helper_and_capture_validation_behave_cleanly() {
        let (tx, _rx) = mpsc::sync_channel(4);
        assert!(VoipPcmCapture::start(None, 0, 1, tx.clone()).is_err());
        assert!(VoipPcmCapture::start(None, 16_000, 0, tx).is_err());

        // Odd dimensions (5x5) and padded stride=6 extract cleanly to tightly packed 4x4 NV12.
        let mut raw = vec![0u8; 6 * 5 + 6 * 3];
        for row in 0..4usize {
            raw[row * 6..row * 6 + 4].fill(81);
        }
        for row in 0..2usize {
            let base = 6 * 5 + row * 6;
            raw[base] = 90;
            raw[base + 1] = 240;
            raw[base + 2] = 90;
            raw[base + 3] = 240;
        }
        let (ew, eh, packed) =
            extract_packed_nv12_even(&raw, 5, 5, 6).expect("odd padded NV12 extracts cleanly");
        assert_eq!((ew, eh), (4, 4));
        assert_eq!(packed.len(), 24);
        assert!(packed[..16].iter().all(|&y| y == 81));
        assert_eq!(&packed[16..20], &[90, 240, 90, 240]);
    }

    #[test]
    fn voip_h264_encoder_and_decoder_roundtrip_nv12_to_rgba() {
        assert!(VoipH264Encoder::new(63, 64, 30, 500_000).is_err());

        let Ok(mut enc) = VoipH264Encoder::new(160, 120, 30, 400_000) else {
            return;
        };
        let Ok(mut dec) = VoipH264Decoder::new() else {
            return;
        };

        assert!(enc.encode_nv12(&[0u8; 10], 160, 120, 0, false).is_err());
        assert!(dec.decode_annex_b(&[]).expect("empty annex-b").is_none());

        let green_rgba = [0u8, 220u8, 0u8, 255u8].repeat(160 * 120);
        let green_nv12 = rgba_to_nv12(&green_rgba, 160, 120).expect("rgba->nv12 160x120");
        let mut decoded_frame = None;
        for i in 0..5i64 {
            let packets = enc
                .encode_nv12(&green_nv12, 160, 120, i * 333_333, i == 0)
                .expect("encode 160x120 NV12");
            for pkt in packets {
                assert!(
                    pkt.windows(4).any(|w| w == [0, 0, 0, 1])
                        || pkt.windows(3).any(|w| w == [0, 0, 1]),
                    "expected Annex-B start code in H.264 packet"
                );
                if let Some(frame) = dec.decode_annex_b(&pkt).expect("decode H.264 packet") {
                    decoded_frame = Some(frame);
                }
            }
        }
        if let Some((w, h, rgba)) = decoded_frame {
            assert_eq!((w, h), (160, 120));
            assert_eq!(rgba.len(), 160 * 120 * 4);
        }

        // Dynamic dimension change triggers clean MFT reconfiguration.
        let blue_rgba = [0u8, 0u8, 220u8, 255u8].repeat(320 * 240);
        let blue_nv12 = rgba_to_nv12(&blue_rgba, 320, 240).expect("rgba->nv12 320x240");
        let packets = enc
            .encode_nv12(&blue_nv12, 320, 240, 2_000_000, true)
            .expect("encode resized 320x240 NV12");
        let mut resized_frame = None;
        for pkt in packets {
            if let Some(frame) = dec.decode_annex_b(&pkt).expect("decode resized H.264 packet") {
                resized_frame = Some(frame);
            }
        }
        if let Some((w, h, rgba)) = resized_frame {
            assert_eq!((w, h), (320, 240));
            assert_eq!(rgba.len(), 320 * 240 * 4);
        }
    }

    #[test]
    fn ensure_sps_pps_on_idr_caches_and_prepends_without_duplication() {
        let mut cached_sps = None;
        let mut cached_pps = None;

        let sps = [0x67u8, 0x42, 0xc0, 0x1e];
        let pps = [0x68u8, 0xce, 0x3c, 0x80];
        let idr = [0x65u8, 0x88, 0x84, 0x21];
        let p_frame = [0x41u8, 0x9a, 0x01, 0x02];

        // Bare IDR before SPS/PPS has been seen passes through untouched.
        let early_idr = [&[0x00, 0x00, 0x01][..], &idr[..]].concat();
        assert_eq!(
            ensure_sps_pps_on_idr(early_idr.clone(), &mut cached_sps, &mut cached_pps),
            early_idr
        );
        assert!(cached_sps.is_none());
        assert!(cached_pps.is_none());

        // Frame 0 with 3-byte start codes caches 4-byte Annex-B SPS+PPS and does not duplicate.
        let frame0 = [
            &[0x00, 0x00, 0x01][..],
            &sps[..],
            &[0x00, 0x00, 0x01][..],
            &pps[..],
            &[0x00, 0x00, 0x00, 0x01][..],
            &idr[..],
        ]
        .concat();
        let out0 = ensure_sps_pps_on_idr(frame0.clone(), &mut cached_sps, &mut cached_pps);
        assert_eq!(out0, frame0);
        let expected_sps = [&[0x00, 0x00, 0x00, 0x01][..], &sps[..]].concat();
        let expected_pps = [&[0x00, 0x00, 0x00, 0x01][..], &pps[..]].concat();
        assert_eq!(cached_sps.as_ref(), Some(&expected_sps));
        assert_eq!(cached_pps.as_ref(), Some(&expected_pps));

        // Non-IDR P-frame is returned unmodified without prepending SPS/PPS.
        let p_pkt = [&[0x00, 0x00, 0x00, 0x01][..], &p_frame[..]].concat();
        assert_eq!(
            ensure_sps_pps_on_idr(p_pkt.clone(), &mut cached_sps, &mut cached_pps),
            p_pkt
        );

        // Subsequent bare IDR gets cached SPS+PPS prepended.
        let bare_idr = [&[0x00, 0x00, 0x00, 0x01][..], &idr[..]].concat();
        let out_idr = ensure_sps_pps_on_idr(bare_idr.clone(), &mut cached_sps, &mut cached_pps);
        assert_eq!(
            out_idr,
            [&expected_sps[..], &expected_pps[..], &bare_idr[..]].concat()
        );

        // Subsequent IDR already carrying updated SPS+PPS updates cache and is not duplicated.
        let updated_sps = [0x67u8, 0x42, 0xc0, 0x1f];
        let full_idr = [
            &[0x00, 0x00, 0x00, 0x01][..],
            &updated_sps[..],
            &[0x00, 0x00, 0x00, 0x01][..],
            &pps[..],
            &[0x00, 0x00, 0x00, 0x01][..],
            &idr[..],
        ]
        .concat();
        assert_eq!(
            ensure_sps_pps_on_idr(full_idr.clone(), &mut cached_sps, &mut cached_pps),
            full_idr
        );
        assert_eq!(
            cached_sps.as_ref(),
            Some(&[&[0x00, 0x00, 0x00, 0x01][..], &updated_sps[..]].concat())
        );

        // IDR carrying SPS only gets [SPS, PPS, IDR] ordering using cached PPS.
        let sps_idr = [
            &[0x00, 0x00, 0x00, 0x01][..],
            &updated_sps[..],
            &[0x00, 0x00, 0x00, 0x01][..],
            &idr[..],
        ]
        .concat();
        let expected_updated_sps = [&[0x00, 0x00, 0x00, 0x01][..], &updated_sps[..]].concat();
        let framed_idr = [&[0x00, 0x00, 0x00, 0x01][..], &idr[..]].concat();
        assert_eq!(
            ensure_sps_pps_on_idr(sps_idr, &mut cached_sps, &mut cached_pps),
            [&expected_updated_sps[..], &expected_pps[..], &framed_idr[..]].concat()
        );

        // IDR carrying PPS only gets [SPS, PPS, IDR] ordering using cached SPS.
        let pps_idr = [
            &[0x00, 0x00, 0x00, 0x01][..],
            &pps[..],
            &[0x00, 0x00, 0x00, 0x01][..],
            &idr[..],
        ]
        .concat();
        assert_eq!(
            ensure_sps_pps_on_idr(pps_idr, &mut cached_sps, &mut cached_pps),
            [&expected_updated_sps[..], &expected_pps[..], &framed_idr[..]].concat()
        );

        // Out-of-order [PPS, SPS, IDR] is normalized to [SPS, PPS, IDR].
        let reversed_idr = [
            &[0x00, 0x00, 0x00, 0x01][..],
            &pps[..],
            &[0x00, 0x00, 0x00, 0x01][..],
            &updated_sps[..],
            &[0x00, 0x00, 0x00, 0x01][..],
            &idr[..],
        ]
        .concat();
        assert_eq!(
            ensure_sps_pps_on_idr(reversed_idr, &mut cached_sps, &mut cached_pps),
            [&expected_updated_sps[..], &expected_pps[..], &framed_idr[..]].concat()
        );
    }

    #[test]
    fn voip_webcam_candidate_rank_prefers_non_undersized_over_tiny_formats() {
        for (target_w, target_h) in [(1280, 720), (640, 480)] {
            let r_720p = voip_webcam_candidate_rank(1280, 720, 30.0, target_w, target_h, 0);
            let r_240p = voip_webcam_candidate_rank(320, 240, 30.0, target_w, target_h, 0);
            let r_120p = voip_webcam_candidate_rank(160, 120, 30.0, target_w, target_h, 0);
            assert!(r_720p < r_240p, "720p must beat 240p for {target_w}x{target_h}");
            assert!(r_720p < r_120p, "720p must beat 120p for {target_w}x{target_h}");
            assert!(r_240p < r_120p, "240p must beat 120p for {target_w}x{target_h}");
        }
        let r_low_fps = voip_webcam_candidate_rank(1280, 720, 10.0, 1280, 720, 0);
        let r_good_fps = voip_webcam_candidate_rank(640, 480, 30.0, 1280, 720, 0);
        assert!(r_good_fps < r_low_fps);
    }

    #[test]
    fn fit_voip_encode_dimensions_and_scale_nv12_bilinear_preserve_geometry_and_planes() {
        assert_eq!(fit_voip_encode_dimensions(1280, 720, 1280, 720), (1280, 720));
        assert_eq!(fit_voip_encode_dimensions(1920, 1080, 1280, 720), (1280, 720));
        assert_eq!(fit_voip_encode_dimensions(1280, 720, 640, 368), (640, 368));
        assert_eq!(fit_voip_encode_dimensions(1280, 720, 640, 360), (640, 360));
        assert_eq!(fit_voip_encode_dimensions(0, 0, 640, 480), (2, 2));
        assert_eq!(fit_voip_encode_dimensions(641, 361, 1280, 720), (640, 360));
        let (fw, fh) = fit_voip_encode_dimensions(1000, 563, 640, 480);
        assert!(fw <= 640 && fh <= 480 && fw >= 2 && fh >= 2);
        assert!(fw.is_multiple_of(2) && fh.is_multiple_of(2));
        let src_ar = 1000.0f64 / 563.0;
        let dst_ar = f64::from(fw) / f64::from(fh);
        assert!((src_ar - dst_ar).abs() < 0.08, "aspect ratio drift too large: {src_ar} vs {dst_ar}");

        // Reject invalid inputs.
        assert!(scale_nv12_bilinear(&[], 3, 2, 2, 2).is_err());
        assert!(scale_nv12_bilinear(&[0u8; 6], 4, 4, 2, 2).is_err());

        // Uniform Y/U/V plane stays exact across downscaling.
        let src_w = 8u32;
        let src_h = 6u32;
        let mut uniform = vec![142u8; (src_w * src_h) as usize];
        for _ in 0..(src_w * src_h / 4) {
            uniform.push(97);
            uniform.push(211);
        }
        let scaled_uniform = scale_nv12_bilinear(&uniform, src_w, src_h, 4, 4).expect("scale uniform");
        assert_eq!(scaled_uniform.len(), 24);
        assert!(scaled_uniform[..16].iter().all(|&y| y == 142));
        for pair in scaled_uniform[16..].as_chunks::<2>().0 {
            assert_eq!(pair, &[97, 211]);
        }

        // Smooth horizontal gradient remains monotonically increasing after downscale.
        let mut grad = vec![0u8; 16 * 8 * 3 / 2];
        for row in 0..8usize {
            for col in 0..16usize {
                grad[row * 16 + col] = (col * 16) as u8;
            }
        }
        for row in 0..4usize {
            for col in 0..8usize {
                let idx = 16 * 8 + row * 16 + col * 2;
                grad[idx] = (64 + col * 20) as u8;
                grad[idx + 1] = (220 - col * 18) as u8;
            }
        }
        let out_grad = scale_nv12_bilinear(&grad, 16, 8, 8, 4).expect("scale gradient");
        assert_eq!(out_grad.len(), 8 * 4 * 3 / 2);
        for row in 0..4usize {
            let line = &out_grad[row * 8..(row + 1) * 8];
            assert!(line.windows(2).all(|w| w[0] < w[1]), "Y gradient not monotonic: {line:?}");
        }
        let uv_line = &out_grad[32..40];
        assert!(uv_line.as_chunks::<2>().0.windows(2).all(|w| w[0][0] < w[1][0] && w[0][1] > w[1][1]));
    }

    #[test]
    fn infer_nv12_layout_and_conversion_handle_16_row_y_plane_padding() {
        let coded_w = 640u32;
        let coded_h = 360u32;
        let padded_len = (coded_w as usize) * 368 * 3 / 2;
        let unpadded_len = (coded_w as usize) * (coded_h as usize) * 3 / 2;
        assert_eq!(infer_nv12_layout(padded_len, coded_w, coded_h, 640), (640, 368));
        assert_eq!(infer_nv12_layout(padded_len + 512, coded_w, coded_h, 640), (640, 368));
        assert_eq!(infer_nv12_layout(padded_len + 65536, coded_w, coded_h, 640), (640, 360));
        assert_eq!(infer_nv12_layout(unpadded_len, coded_w, coded_h, 640), (640, 360));
        assert_eq!(infer_nv12_layout(unpadded_len, coded_w, coded_h, 768), (640, 360));

        // 4x360 frame with 16-row padded Y plane (y_plane_height = 368) reads UV from row 368.
        let w = 4u32;
        let h = 360u32;
        let y_plane_h = 368usize;
        let mut raw = vec![16u8; (w as usize) * y_plane_h * 3 / 2];
        // Fill visible Y rows with 81, padding rows (360..368) with 235 to verify they are skipped.
        raw[..(w as usize) * (h as usize)].fill(81);
        raw[(w as usize) * (h as usize)..(w as usize) * y_plane_h].fill(235);
        // Set UV at the padded offset (row 368) to neutral red-ish (U=90, V=240).
        let uv_start = (w as usize) * y_plane_h;
        for pair in raw[uv_start..].as_chunks_mut::<2>().0 {
            pair[0] = 90;
            pair[1] = 240;
        }
        let rgba = nv12_to_rgba_with_plane_height(&raw, w, h, w as usize, y_plane_h)
            .expect("padded Y-plane NV12 converts cleanly");
        assert_eq!(rgba.len(), (w as usize) * (h as usize) * 4);
        let expected = yuv_bt601_to_rgba(81, 90, 240);
        assert_eq!(&rgba[..4], &expected);
        assert_eq!(&rgba[rgba.len() - 4..], &expected);
        assert!(nv12_to_rgba_with_plane_height(&raw, w, h, w as usize, 359).is_err());
    }

    #[test]
    fn infer_nv12_layout_handles_32_and_64_row_alignment_and_yuv_matrices() {
        let len_736 = 1280 * 736 * 3 / 2;
        let len_768 = 1280 * 768 * 3 / 2;
        assert_eq!(infer_nv12_layout(len_736, 1280, 720, 1280), (1280, 736));
        assert_eq!(infer_nv12_layout(len_768, 1280, 720, 1280), (1280, 768));

        let lim_601 = yuv_to_rgba(128, 90, 210, YuvColorSpace::Bt601Limited);
        let full_601 = yuv_to_rgba(128, 90, 210, YuvColorSpace::Bt601Full);
        let lim_709 = yuv_to_rgba(128, 90, 210, YuvColorSpace::Bt709Limited);
        let full_709 = yuv_to_rgba(128, 90, 210, YuvColorSpace::Bt709Full);
        assert_ne!(lim_601, full_601);
        assert_ne!(lim_601, lim_709);
        assert_ne!(lim_709, full_709);
    }
}
