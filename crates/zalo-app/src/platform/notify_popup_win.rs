use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicIsize, AtomicU32, Ordering};
use std::sync::{Arc, Mutex, OnceLock, mpsc};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use image::imageops::FilterType;
use windows::Win32::Foundation::{COLORREF, HWND, LPARAM, LRESULT, POINT, RECT, WPARAM};
use windows::Win32::Graphics::Dwm::{
    DWMWA_USE_IMMERSIVE_DARK_MODE, DWMWINDOWATTRIBUTE, DwmSetWindowAttribute,
};
use windows::Win32::Graphics::Gdi::{
    BI_RGB, BITMAPINFO, BITMAPINFOHEADER, BeginPaint, BitBlt, CLEARTYPE_QUALITY,
    CLIP_DEFAULT_PRECIS, CreateCompatibleDC, CreateDIBSection, CreateFontW, DEFAULT_CHARSET,
    DEFAULT_PITCH, DIB_RGB_COLORS, DT_CALCRECT, DT_CENTER, DT_END_ELLIPSIS, DT_NOPREFIX,
    DT_SINGLELINE, DT_VCENTER, DeleteDC, DeleteObject, DrawTextW, EndPaint, FF_SWISS, FW_BOLD,
    FW_NORMAL, FW_SEMIBOLD, GdiFlush, GetDC, GetDeviceCaps, GetMonitorInfoW, HBITMAP, HDC, HFONT,
    HGDIOBJ, HMONITOR, InvalidateRect, LOGPIXELSX, MONITOR_DEFAULTTOPRIMARY, MONITORINFO,
    MonitorFromPoint, OUT_DEFAULT_PRECIS, PAINTSTRUCT, ReleaseDC, SRCCOPY, SelectObject, SetBkMode,
    SetTextColor, TRANSPARENT,
};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::HiDpi::{GetDpiForMonitor, GetDpiForWindow, MDT_EFFECTIVE_DPI};
use windows::Win32::UI::Input::KeyboardAndMouse::{TME_LEAVE, TRACKMOUSEEVENT, TrackMouseEvent};
use windows::Win32::UI::WindowsAndMessaging::{
    CS_HREDRAW, CS_VREDRAW, CreateWindowExW, DefWindowProcW, DestroyWindow, DispatchMessageW,
    GetMessageW, HTCLIENT, HWND_TOPMOST, IDC_HAND, KillTimer, LWA_ALPHA, LoadCursorW,
    MA_NOACTIVATE, MSG, PostMessageW, PostQuitMessage, RegisterClassExW, SPI_GETWORKAREA, SW_HIDE,
    SWP_NOACTIVATE, SWP_NOSIZE, SWP_NOZORDER, SWP_SHOWWINDOW, SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS,
    SetCursor, SetLayeredWindowAttributes, SetTimer, SetWindowPos, ShowWindow,
    SystemParametersInfoW, TranslateMessage, WM_APP, WM_CLOSE, WM_DESTROY, WM_DISPLAYCHANGE,
    WM_DPICHANGED, WM_ERASEBKGND, WM_LBUTTONDOWN, WM_LBUTTONUP, WM_MOUSEACTIVATE, WM_MOUSEMOVE,
    WM_PAINT, WM_RBUTTONUP, WM_SETCURSOR, WM_TIMER, WNDCLASSEXW, WS_CLIPCHILDREN, WS_CLIPSIBLINGS,
    WS_EX_LAYERED, WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW, WS_EX_TOPMOST, WS_POPUP,
};
use windows::core::{PCWSTR, w};

use super::ToastAction;

pub(super) const NOTIFY_POPUP_CLASS_NAME: &str = "ZaloRustNotifyPopupClass";

const POPUP_BASE_W: i32 = 352;
const POPUP_BASE_H: i32 = 82;
const POPUP_MARGIN_PX: i32 = 8;
const AVATAR_SIZE_PX: i32 = 52;
const AVATAR_LEFT_PX: i32 = 12;
const TEXT_GAP_PX: i32 = 12;
const RIGHT_PAD_PX: i32 = 28;
const CLOSE_BTN_SIZE_PX: i32 = 20;
const CLOSE_BTN_INSET_PX: i32 = 4;

const POPUP_AUTO_HIDE_MS: u32 = 10_000;
const POPUP_HOVER_RESUME_MS: u32 = 4_000;
const POPUP_TIMER_ID: usize = 1;
const POPUP_ANIM_TIMER_ID: usize = 2;
const POPUP_ANIM_TICK_MS: u32 = 16;
const POPUP_ENTER_MS: f32 = 200.0;
const POPUP_EXIT_MS: f32 = 150.0;

const DWMWA_WINDOW_CORNER_PREFERENCE: DWMWINDOWATTRIBUTE = DWMWINDOWATTRIBUTE(33);
const DWMWCP_ROUND: i32 = 2;

const WM_APP_POPUP_SHOW: u32 = WM_APP + 101;
const WM_APP_POPUP_HIDE: u32 = WM_APP + 102;
const WM_APP_POPUP_THEME: u32 = WM_APP + 103;
const WM_APP_POPUP_QUIT: u32 = WM_APP + 104;
const WM_MOUSELEAVE_MSG: u32 = 0x02A3;

#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum PopupClickAction {
    FocusThread { thread_id: String, thread_type: i32 },
    OpenFriendRequests,
    ShowWindow,
}

#[derive(Debug, Clone)]
pub(super) struct PopupNotificationPayload {
    pub title: String,
    pub body: String,
    pub avatar_path: Option<PathBuf>,
    pub group: Option<String>,
    pub click_action: PopupClickAction,
}

#[derive(Clone, Copy)]
struct PopupPalette {
    bg: (u8, u8, u8),
    border: (u8, u8, u8),
    title: (u8, u8, u8),
    body: (u8, u8, u8),
    urgency: (u8, u8, u8),
    close_fg: (u8, u8, u8),
    close_hover_fg: (u8, u8, u8),
    close_hover_bg: (u8, u8, u8),
}

const DARK_POPUP_PALETTE: PopupPalette = PopupPalette {
    bg: (0x22, 0x26, 0x2b),
    border: (0x34, 0x3a, 0x42),
    title: (0xdf, 0xe2, 0xe7),
    body: (0x9f, 0xac, 0xbc),
    urgency: (0xdb, 0x34, 0x2e),
    close_fg: (0x7f, 0x8c, 0x99),
    close_hover_fg: (0xdf, 0xe2, 0xe7),
    close_hover_bg: (0x33, 0x39, 0x42),
};

const LIGHT_POPUP_PALETTE: PopupPalette = PopupPalette {
    bg: (0xff, 0xff, 0xff),
    border: (0xdd, 0xe2, 0xea),
    title: (0x08, 0x1b, 0x3a),
    body: (0x5a, 0x69, 0x81),
    urgency: (0xdb, 0x34, 0x2e),
    close_fg: (0x7f, 0x8c, 0x99),
    close_hover_fg: (0x08, 0x1b, 0x3a),
    close_hover_bg: (0xed, 0xf0, 0xf5),
};

#[derive(Clone)]
struct DecodedAvatar {
    diameter: i32,
    rgba: Vec<u8>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum PopupAnimPhase {
    Idle,
    Entering,
    Exiting,
}

struct PopupInnerState {
    pending: Option<PopupNotificationPayload>,
    active: Option<PopupNotificationPayload>,
    avatar: Option<DecodedAvatar>,
    avatar_initials: String,
    avatar_fallback_rgb: (u8, u8, u8),
    visible: bool,
    hovered: bool,
    close_hovered: bool,
    close_pressed: bool,
    width: i32,
    height: i32,
    scale: f32,
    anim_phase: PopupAnimPhase,
    anim_start: Option<Instant>,
    target_x: i32,
    target_y: i32,
}

impl Default for PopupInnerState {
    fn default() -> Self {
        Self {
            pending: None,
            active: None,
            avatar: None,
            avatar_initials: String::new(),
            avatar_fallback_rgb: (0x00, 0x68, 0xff),
            visible: false,
            hovered: false,
            close_hovered: false,
            close_pressed: false,
            width: POPUP_BASE_W,
            height: POPUP_BASE_H,
            scale: 1.0,
            anim_phase: PopupAnimPhase::Idle,
            anim_start: None,
            target_x: 0,
            target_y: 0,
        }
    }
}

struct PopupShared {
    hwnd: AtomicIsize,
    dpi: AtomicU32,
    dark_mode: AtomicBool,
    cleaned_up: AtomicBool,
    state: Mutex<PopupInnerState>,
}

struct PopupController {
    shared: Arc<PopupShared>,
    thread_handle: Mutex<Option<JoinHandle<()>>>,
}

static POPUP_CONTROLLER: OnceLock<Mutex<Option<PopupController>>> = OnceLock::new();
static POPUP_INSTANCES: OnceLock<Mutex<HashMap<isize, Arc<PopupShared>>>> = OnceLock::new();
static POPUP_DARK_MODE: OnceLock<AtomicBool> = OnceLock::new();
static POPUP_SHUTTING_DOWN: AtomicBool = AtomicBool::new(false);

fn controller_slot() -> &'static Mutex<Option<PopupController>> {
    POPUP_CONTROLLER.get_or_init(|| Mutex::new(None))
}

fn popup_instances() -> &'static Mutex<HashMap<isize, Arc<PopupShared>>> {
    POPUP_INSTANCES.get_or_init(|| Mutex::new(HashMap::new()))
}

fn dark_mode_flag() -> &'static AtomicBool {
    POPUP_DARK_MODE.get_or_init(|| AtomicBool::new(super::windows::is_system_dark_mode()))
}

const fn colorref_rgb(rgb: (u8, u8, u8)) -> COLORREF {
    COLORREF(((rgb.2 as u32) << 16) | ((rgb.1 as u32) << 8) | (rgb.0 as u32))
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
            let _ = unsafe { DeleteObject(HGDIOBJ(self.0.0)) };
        }
    }
}

struct FontGuard(HFONT);
impl Drop for FontGuard {
    fn drop(&mut self) {
        if !self.0.is_invalid() {
            let _ = unsafe { DeleteObject(HGDIOBJ(self.0.0)) };
        }
    }
}

impl PopupController {
    fn start(initial_dark: bool) -> Option<Self> {
        let shared = Arc::new(PopupShared {
            hwnd: AtomicIsize::new(0),
            dpi: AtomicU32::new(96),
            dark_mode: AtomicBool::new(initial_dark),
            cleaned_up: AtomicBool::new(false),
            state: Mutex::new(PopupInnerState::default()),
        });

        let (ready_tx, ready_rx) = mpsc::sync_channel::<bool>(1);
        let thread_shared = Arc::clone(&shared);
        let spawned = std::thread::Builder::new()
            .name("zalo-notify-popup".to_string())
            .spawn(move || run_popup_message_loop(thread_shared, ready_tx));

        let handle = spawned.ok()?;
        let created_ok = ready_rx
            .recv_timeout(std::time::Duration::from_secs(2))
            .unwrap_or(false);
        if !created_ok || shared.hwnd.load(Ordering::Acquire) == 0 {
            let _ = handle.join();
            return None;
        }

        Some(Self {
            shared,
            thread_handle: Mutex::new(Some(handle)),
        })
    }

    fn current_hwnd(&self) -> Option<HWND> {
        let raw = self.shared.hwnd.load(Ordering::Acquire);
        (raw != 0).then_some(HWND(raw as *mut core::ffi::c_void))
    }

    fn post_show(&self, payload: PopupNotificationPayload) -> bool {
        let Some(hwnd) = self.current_hwnd() else {
            return false;
        };
        let Ok(mut inner) = self.shared.state.lock() else {
            return false;
        };
        inner.pending = Some(payload);
        drop(inner);
        unsafe { PostMessageW(Some(hwnd), WM_APP_POPUP_SHOW, WPARAM(0), LPARAM(0)) }.is_ok()
    }

    fn post_hide(&self, group_filter: Option<&str>) {
        let Some(hwnd) = self.current_hwnd() else {
            return;
        };
        if let Some(target_group) = group_filter {
            let clean = target_group.trim();
            if clean.is_empty() {
                return;
            }
            let Ok(inner) = self.shared.state.lock() else {
                return;
            };
            let matches_active = inner
                .active
                .as_ref()
                .and_then(|p| p.group.as_deref())
                .is_some_and(|g| g.eq_ignore_ascii_case(clean));
            let matches_pending = inner
                .pending
                .as_ref()
                .and_then(|p| p.group.as_deref())
                .is_some_and(|g| g.eq_ignore_ascii_case(clean));
            if !matches_active && !matches_pending {
                return;
            }
        }
        let _ = unsafe { PostMessageW(Some(hwnd), WM_APP_POPUP_HIDE, WPARAM(0), LPARAM(0)) };
    }

    fn post_theme(&self, dark_mode: bool) {
        self.shared.dark_mode.store(dark_mode, Ordering::Release);
        if let Some(hwnd) = self.current_hwnd() {
            let _ = unsafe { PostMessageW(Some(hwnd), WM_APP_POPUP_THEME, WPARAM(0), LPARAM(0)) };
        }
    }

    fn shutdown(&self) {
        if self.shared.cleaned_up.swap(true, Ordering::AcqRel) {
            return;
        }
        let raw_hwnd = self.shared.hwnd.swap(0, Ordering::AcqRel);
        if raw_hwnd != 0 {
            let hwnd = HWND(raw_hwnd as *mut core::ffi::c_void);
            let _ = unsafe { PostMessageW(Some(hwnd), WM_APP_POPUP_QUIT, WPARAM(0), LPARAM(0)) };
        }
        if let Ok(mut guard) = self.thread_handle.lock()
            && let Some(handle) = guard.take()
            && handle.thread().id() != std::thread::current().id()
        {
            let _ = handle.join();
        }
    }
}

pub(super) fn show(payload: PopupNotificationPayload) -> bool {
    if POPUP_SHUTTING_DOWN.load(Ordering::Acquire) {
        return false;
    }
    let initial_dark = dark_mode_flag().load(Ordering::Acquire);
    let Ok(mut slot) = controller_slot().lock() else {
        return false;
    };
    if slot.is_none() {
        *slot = PopupController::start(initial_dark);
    }
    let Some(ctrl) = slot.as_ref() else {
        return false;
    };
    ctrl.shared.dark_mode.store(initial_dark, Ordering::Release);
    if ctrl.post_show(payload.clone()) {
        return true;
    }
    if let Some(old) = slot.take() {
        old.shutdown();
    }
    *slot = PopupController::start(initial_dark);
    slot.as_ref()
        .is_some_and(|restarted| restarted.post_show(payload))
}

pub(super) fn set_dark_mode(dark_mode: bool) {
    dark_mode_flag().store(dark_mode, Ordering::Release);
    if let Ok(slot) = controller_slot().lock()
        && let Some(ctrl) = slot.as_ref()
    {
        ctrl.post_theme(dark_mode);
    }
}

pub(super) fn dismiss_if_group(group: &str) {
    if let Ok(slot) = controller_slot().lock()
        && let Some(ctrl) = slot.as_ref()
    {
        ctrl.post_hide(Some(group));
    }
}

pub(super) fn dismiss_all() {
    if let Ok(slot) = controller_slot().lock()
        && let Some(ctrl) = slot.as_ref()
    {
        ctrl.post_hide(None);
    }
}

pub(super) fn shutdown() {
    POPUP_SHUTTING_DOWN.store(true, Ordering::Release);
    let ctrl = controller_slot().lock().ok().and_then(|mut s| s.take());
    if let Some(ctrl) = ctrl {
        ctrl.shutdown();
    }
}

fn split_urgency_prefix(title: &str) -> (Option<&str>, &str) {
    for prefix in [
        "Khẩn cấp - ",
        "Quan trọng - ",
        "Urgent - ",
        "Important - ",
        "[Khẩn cấp] ",
        "[Quan trọng] ",
        "[Urgent] ",
        "[Important] ",
    ] {
        if let Some(rest) = title.strip_prefix(prefix) {
            return (Some(prefix), rest);
        }
    }
    (None, title)
}

fn flatten_notification_body(body: &str) -> String {
    let mut out = String::with_capacity(body.len());
    let mut pending_space = false;
    for ch in body.chars() {
        if ch == '\r' || ch == '\n' || ch.is_whitespace() {
            if !out.is_empty() {
                pending_space = true;
            }
        } else {
            if pending_space {
                out.push(' ');
                pending_space = false;
            }
            out.push(ch);
        }
    }
    out
}

fn initial_avatar_text(title: &str) -> String {
    let (_, clean_title) = split_urgency_prefix(title.trim());
    let stripped = clean_title
        .strip_prefix("Nhóm: ")
        .or_else(|| clean_title.strip_prefix("Group: "))
        .unwrap_or(clean_title)
        .trim();
    let mut chars = Vec::new();
    for word in stripped.split_whitespace() {
        if let Some(ch) = word.chars().find(|c| c.is_alphanumeric()) {
            chars.push(ch.to_uppercase().next().unwrap_or(ch));
            if chars.len() >= 2 {
                break;
            }
        }
    }
    if chars.is_empty() {
        "Z".to_string()
    } else {
        chars.into_iter().collect()
    }
}

fn fallback_avatar_rgb(title: &str) -> (u8, u8, u8) {
    const PALETTE: [(u8, u8, u8); 6] = [
        (0x00, 0x68, 0xff),
        (0x18, 0x90, 0xff),
        (0x22, 0xa0, 0x6b),
        (0xd9, 0x77, 0x06),
        (0x7c, 0x3a, 0xed),
        (0xdb, 0x27, 0x77),
    ];
    let trimmed = title.trim();
    if trimmed.eq_ignore_ascii_case("Zalo") {
        return PALETTE[0];
    }
    let mut hash = 2_166_136_261u32;
    for byte in trimmed.as_bytes() {
        hash ^= u32::from(*byte);
        hash = hash.wrapping_mul(16_777_619);
    }
    PALETTE[(hash as usize) % PALETTE.len()]
}

fn compute_popup_rect(work_area: RECT, dpi: u32) -> (i32, i32, i32, i32, f32) {
    let scale = (dpi as f32 / 96.0).clamp(1.0, 4.0);
    let w = ((POPUP_BASE_W as f32) * scale).round() as i32;
    let h = ((POPUP_BASE_H as f32) * scale).round() as i32;
    let margin = ((POPUP_MARGIN_PX as f32) * scale).round() as i32;
    let x = (work_area.right - w - margin).max(work_area.left);
    let y = (work_area.bottom - h - margin).max(work_area.top);
    (x, y, w, h, scale)
}

fn query_primary_work_area_and_dpi(hwnd: HWND) -> (RECT, u32) {
    let mut pt_zero = POINT { x: 0, y: 0 };
    let hmon: HMONITOR = unsafe { MonitorFromPoint(pt_zero, MONITOR_DEFAULTTOPRIMARY) };
    let mut mi = MONITORINFO {
        cbSize: u32::try_from(std::mem::size_of::<MONITORINFO>()).unwrap_or(40),
        ..Default::default()
    };
    let mut work_area = if unsafe { GetMonitorInfoW(hmon, &mut mi) }.as_bool() {
        mi.rcWork
    } else {
        let mut rect = RECT::default();
        let _ = unsafe {
            SystemParametersInfoW(
                SPI_GETWORKAREA,
                0,
                Some((&mut rect as *mut RECT).cast()),
                SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS(0),
            )
        };
        if rect.right > rect.left && rect.bottom > rect.top {
            rect
        } else {
            pt_zero.x = 1280;
            pt_zero.y = 720;
            RECT {
                left: 0,
                top: 0,
                right: pt_zero.x,
                bottom: pt_zero.y,
            }
        }
    };

    if work_area.right <= work_area.left || work_area.bottom <= work_area.top {
        work_area = RECT {
            left: 0,
            top: 0,
            right: 1280,
            bottom: 720,
        };
    }

    let mut dpi_x = 0u32;
    let mut dpi_y = 0u32;
    if unsafe { GetDpiForMonitor(hmon, MDT_EFFECTIVE_DPI, &mut dpi_x, &mut dpi_y) }.is_ok()
        && dpi_x >= 96
    {
        return (work_area, dpi_x);
    }
    let win_dpi = unsafe { GetDpiForWindow(hwnd) };
    if win_dpi >= 96 {
        return (work_area, win_dpi);
    }
    let hdc = unsafe { GetDC(None) };
    if !hdc.is_invalid() {
        let _guard = ScreenDcGuard(hdc);
        let log_dpi = unsafe { GetDeviceCaps(Some(hdc), LOGPIXELSX) };
        if log_dpi >= 96 {
            return (work_area, log_dpi as u32);
        }
    }
    (work_area, 96)
}

fn close_button_rect(width: i32, height: i32, scale: f32) -> (i32, i32, i32, i32) {
    let btn_size = ((CLOSE_BTN_SIZE_PX as f32) * scale).round().max(16.0) as i32;
    let inset = ((CLOSE_BTN_INSET_PX as f32) * scale).round().max(2.0) as i32;
    let left = (width - btn_size - inset).max(0);
    let top = inset.min((height - btn_size).max(0));
    (left, top, left + btn_size, top + btn_size)
}

fn is_point_in_close_button(x: i32, y: i32, width: i32, height: i32, scale: f32) -> bool {
    let (left, top, right, bottom) = close_button_rect(width, height, scale);
    x >= left && x < right && y >= top && y < bottom
}

fn decode_circle_avatar(path: &Path, diameter: i32) -> Option<DecodedAvatar> {
    if diameter <= 0 || !path.is_file() {
        return None;
    }
    let bytes = std::fs::read(path).ok()?;
    let img = image::load_from_memory(&bytes).ok()?;
    let rgba = img.to_rgba8();
    let (sw, sh) = rgba.dimensions();
    if sw == 0 || sh == 0 {
        return None;
    }
    let side = sw.min(sh);
    let crop_x = (sw - side) / 2;
    let crop_y = (sh - side) / 2;
    let cropped = image::imageops::crop_imm(&rgba, crop_x, crop_y, side, side).to_image();
    let dim_u = u32::try_from(diameter).ok()?;
    let resized = image::imageops::resize(&cropped, dim_u, dim_u, FilterType::CatmullRom);
    Some(DecodedAvatar {
        diameter,
        rgba: resized.into_raw(),
    })
}

fn blend_pixel_bgra(pixels: &mut [u8], stride: usize, x: i32, y: i32, rgb: (u8, u8, u8), cov: f32) {
    if x < 0 || y < 0 || cov <= 0.0 {
        return;
    }
    let alpha = cov.clamp(0.0, 1.0);
    let idx = (y as usize) * stride + (x as usize) * 4;
    if idx + 3 >= pixels.len() {
        return;
    }
    let inv = 1.0 - alpha;
    pixels[idx] = (f32::from(rgb.2) * alpha + f32::from(pixels[idx]) * inv).round() as u8;
    pixels[idx + 1] = (f32::from(rgb.1) * alpha + f32::from(pixels[idx + 1]) * inv).round() as u8;
    pixels[idx + 2] = (f32::from(rgb.0) * alpha + f32::from(pixels[idx + 2]) * inv).round() as u8;
    pixels[idx + 3] = 255;
}

fn smoothstep01(t: f32) -> f32 {
    let c = t.clamp(0.0, 1.0);
    c * c * (3.0 - 2.0 * c)
}

fn composite_circle_avatar(
    pixels: &mut [u8],
    (width, height): (i32, i32),
    (left, top, diameter): (i32, i32, i32),
    avatar: Option<&DecodedAvatar>,
    fallback_rgb: (u8, u8, u8),
    rim_rgb: (u8, u8, u8),
) {
    if diameter <= 0 {
        return;
    }
    let stride = (width.max(0) as usize) * 4;
    let radius = (diameter as f32) * 0.5;
    let center = radius - 0.5;
    let av_dim = avatar.map_or(0, |a| a.diameter);

    for py in 0..diameter {
        let dy = py as f32 - center;
        let dst_y = top + py;
        if dst_y < 0 || dst_y >= height {
            continue;
        }
        for px in 0..diameter {
            let dst_x = left + px;
            if dst_x < 0 || dst_x >= width {
                continue;
            }
            let dx = px as f32 - center;
            let dist = (dx * dx + dy * dy).sqrt();
            let cov = smoothstep01(radius + 0.5 - dist);
            if cov <= 0.0 {
                continue;
            }

            let src_rgb = if let Some(av) = avatar
                && av_dim > 0
            {
                let sx = ((px * av_dim) / diameter).clamp(0, av_dim - 1) as usize;
                let sy = ((py * av_dim) / diameter).clamp(0, av_dim - 1) as usize;
                let s_idx = (sy * (av_dim as usize) + sx) * 4;
                if s_idx + 3 < av.rgba.len() {
                    let a = f32::from(av.rgba[s_idx + 3]) / 255.0;
                    if a >= 0.99 {
                        (av.rgba[s_idx], av.rgba[s_idx + 1], av.rgba[s_idx + 2])
                    } else {
                        let inv_a = 1.0 - a;
                        (
                            (f32::from(av.rgba[s_idx]) * a + f32::from(fallback_rgb.0) * inv_a)
                                .round() as u8,
                            (f32::from(av.rgba[s_idx + 1]) * a + f32::from(fallback_rgb.1) * inv_a)
                                .round() as u8,
                            (f32::from(av.rgba[s_idx + 2]) * a + f32::from(fallback_rgb.2) * inv_a)
                                .round() as u8,
                        )
                    }
                } else {
                    fallback_rgb
                }
            } else {
                fallback_rgb
            };

            blend_pixel_bgra(pixels, stride, dst_x, dst_y, src_rgb, cov);

            if dist > radius - 1.25 && dist < radius + 0.35 {
                let rim_alpha = smoothstep01(1.0 - (dist - (radius - 0.45)).abs() / 0.85) * 0.45;
                blend_pixel_bgra(pixels, stride, dst_x, dst_y, rim_rgb, rim_alpha);
            }
        }
    }
}

fn dist_point_to_segment(px: f32, py: f32, ax: f32, ay: f32, bx: f32, by: f32) -> f32 {
    let vx = bx - ax;
    let vy = by - ay;
    let wx = px - ax;
    let wy = py - ay;
    let len_sq = vx * vx + vy * vy;
    if len_sq <= 1e-6 {
        return (wx * wx + wy * wy).sqrt();
    }
    let t = ((wx * vx + wy * vy) / len_sq).clamp(0.0, 1.0);
    let dx = wx - t * vx;
    let dy = wy - t * vy;
    (dx * dx + dy * dy).sqrt()
}

fn popup_enter_offset_and_alpha(t: f32, scale: f32) -> (i32, u8) {
    let c = t.clamp(0.0, 1.0);
    let eased = 1.0 - (1.0 - c).powi(3);
    let dx = (24.0 * scale.max(0.0) * (1.0 - eased)).round() as i32;
    let alpha = (255.0 * eased).round().clamp(0.0, 255.0) as u8;
    (dx, alpha)
}

fn popup_exit_offset_and_alpha(t: f32, scale: f32) -> (i32, u8) {
    let c = t.clamp(0.0, 1.0);
    let eased = c.powi(3);
    let dx = (14.0 * scale.max(0.0) * eased).round() as i32;
    let alpha = (255.0 * (1.0 - eased)).round().clamp(0.0, 255.0) as u8;
    (dx, alpha)
}

fn draw_close_button_bgra(
    pixels: &mut [u8],
    width: i32,
    height: i32,
    scale: f32,
    pal: PopupPalette,
    close_hovered: bool,
    close_pressed: bool,
) {
    let (left, top, right, bottom) = close_button_rect(width, height, scale);
    let stride = (width.max(0) as usize) * 4;
    let cx = (left + right) as f32 * 0.5 - 0.5;
    let cy = (top + bottom) as f32 * 0.5 - 0.5;
    let btn_radius = ((right - left) as f32) * 0.5;

    if close_hovered || close_pressed {
        for py in top..bottom {
            if py < 0 || py >= height {
                continue;
            }
            for px in left..right {
                if px < 0 || px >= width {
                    continue;
                }
                let dist = (((px as f32) - cx).powi(2) + ((py as f32) - cy).powi(2)).sqrt();
                let cov = smoothstep01(btn_radius - dist);
                blend_pixel_bgra(pixels, stride, px, py, pal.close_hover_bg, cov);
                if close_pressed {
                    blend_pixel_bgra(pixels, stride, px, py, pal.close_hover_fg, cov * 0.16);
                }
            }
        }
    }

    let arm = (4.0 * scale).max(3.0);
    let stroke_r = (0.75 * scale).max(0.65);
    let fg = if close_hovered || close_pressed {
        pal.close_hover_fg
    } else {
        pal.close_fg
    };

    for py in top..bottom {
        if py < 0 || py >= height {
            continue;
        }
        for px in left..right {
            if px < 0 || px >= width {
                continue;
            }
            let d1 = dist_point_to_segment(
                px as f32,
                py as f32,
                cx - arm,
                cy - arm,
                cx + arm,
                cy + arm,
            );
            let d2 = dist_point_to_segment(
                px as f32,
                py as f32,
                cx - arm,
                cy + arm,
                cx + arm,
                cy - arm,
            );
            let d = d1.min(d2);
            if d < stroke_r + 0.85 {
                let cov = smoothstep01(stroke_r + 0.65 - d);
                blend_pixel_bgra(pixels, stride, px, py, fg, cov);
            }
        }
    }
}

fn fill_background_and_border(
    pixels: &mut [u8],
    width: i32,
    height: i32,
    pal: PopupPalette,
) {
    let w = width.max(0) as usize;
    let h = height.max(0) as usize;
    let stride = w * 4;
    for y in 0..h {
        let is_y_edge = y == 0 || y + 1 == h;
        for x in 0..w {
            let is_edge = is_y_edge || x == 0 || x + 1 == w;
            let rgb = if is_edge { pal.border } else { pal.bg };
            let idx = y * stride + x * 4;
            if idx + 3 < pixels.len() {
                pixels[idx] = rgb.2;
                pixels[idx + 1] = rgb.1;
                pixels[idx + 2] = rgb.0;
                pixels[idx + 3] = 255;
            }
        }
    }
}

fn to_wide_vec(text: &str) -> Vec<u16> {
    text.encode_utf16().collect()
}

fn create_segoe_font(height_px: i32, weight: i32) -> HFONT {
    unsafe {
        CreateFontW(
            -height_px.max(10),
            0,
            0,
            0,
            weight,
            0,
            0,
            0,
            DEFAULT_CHARSET,
            OUT_DEFAULT_PRECIS,
            CLIP_DEFAULT_PRECIS,
            CLEARTYPE_QUALITY,
            u32::from(DEFAULT_PITCH.0 | FF_SWISS.0),
            w!("Segoe UI"),
        )
    }
}

fn draw_single_line_text(
    hdc: HDC,
    text: &str,
    rect: &mut RECT,
    rgb: (u8, u8, u8),
    centered: bool,
) {
    if text.is_empty() || rect.right <= rect.left || rect.bottom <= rect.top {
        return;
    }
    let mut wide = to_wide_vec(text);
    let mut flags = DT_SINGLELINE | DT_VCENTER | DT_NOPREFIX;
    flags |= if centered { DT_CENTER } else { DT_END_ELLIPSIS };
    unsafe {
        let _ = SetTextColor(hdc, colorref_rgb(rgb));
        let _ = DrawTextW(hdc, &mut wide, rect, flags);
    }
}

fn measure_single_line_width(hdc: HDC, text: &str) -> i32 {
    if text.is_empty() {
        return 0;
    }
    let mut wide = to_wide_vec(text);
    let mut rc = RECT::default();
    unsafe {
        let _ = DrawTextW(
            hdc,
            &mut wide,
            &mut rc,
            DT_SINGLELINE | DT_NOPREFIX | DT_CALCRECT,
        );
    }
    (rc.right - rc.left).max(0)
}

fn paint_popup(hwnd: HWND, shared: &PopupShared) {
    let mut ps = PAINTSTRUCT::default();
    let paint_dc = unsafe { BeginPaint(hwnd, &mut ps) };
    if paint_dc.is_invalid() {
        return;
    }

    let dark_mode = shared.dark_mode.load(Ordering::Acquire);
    let pal = if dark_mode {
        DARK_POPUP_PALETTE
    } else {
        LIGHT_POPUP_PALETTE
    };

    let (
        width,
        height,
        scale,
        title,
        body,
        avatar,
        avatar_initials,
        avatar_rgb,
        close_hovered,
        close_pressed,
    ) =
        if let Ok(guard) = shared.state.lock() {
            let (title, body) = guard
                .active
                .as_ref()
                .map(|p| (p.title.clone(), p.body.clone()))
                .unwrap_or_default();
            (
                guard.width.max(120),
                guard.height.max(48),
                guard.scale.clamp(1.0, 4.0),
                title,
                body,
                guard.avatar.clone(),
                guard.avatar_initials.clone(),
                guard.avatar_fallback_rgb,
                guard.close_hovered,
                guard.close_pressed,
            )
        } else {
            let _ = unsafe { EndPaint(hwnd, &ps) };
            return;
        };

    let mem_dc = unsafe { CreateCompatibleDC(Some(paint_dc)) };
    if mem_dc.is_invalid() {
        let _ = unsafe { EndPaint(hwnd, &ps) };
        return;
    }
    let _mem_dc_guard = MemDcGuard(mem_dc);

    let bmi = BITMAPINFO {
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
    let Ok(hbm) = (unsafe {
        CreateDIBSection(Some(mem_dc), &bmi, DIB_RGB_COLORS, &mut bits_ptr, None, 0)
    }) else {
        let _ = unsafe { EndPaint(hwnd, &ps) };
        return;
    };
    let _hbm_guard = BitmapGuard(hbm);
    if bits_ptr.is_null() {
        let _ = unsafe { EndPaint(hwnd, &ps) };
        return;
    }

    let old_bmp = unsafe { SelectObject(mem_dc, HGDIOBJ(hbm.0)) };

    let byte_len = (width as usize) * (height as usize) * 4;
    let pixels = unsafe { std::slice::from_raw_parts_mut(bits_ptr.cast::<u8>(), byte_len) };
    fill_background_and_border(pixels, width, height, pal);

    let av_size = ((AVATAR_SIZE_PX as f32) * scale).round() as i32;
    let av_left = ((AVATAR_LEFT_PX as f32) * scale).round() as i32;
    let av_top = ((height - av_size) / 2).max(2);
    composite_circle_avatar(
        pixels,
        (width, height),
        (av_left, av_top, av_size),
        avatar.as_ref(),
        avatar_rgb,
        pal.border,
    );
    draw_close_button_bgra(
        pixels,
        width,
        height,
        scale,
        pal,
        close_hovered,
        close_pressed,
    );
    let _ = unsafe { GdiFlush() };

    let _ = unsafe { SetBkMode(mem_dc, TRANSPARENT) };

    if avatar.is_none() && !avatar_initials.is_empty() {
        let initials_font = create_segoe_font((19.0 * scale).round() as i32, FW_BOLD.0 as i32);
        let _initials_guard = FontGuard(initials_font);
        let old_f = unsafe { SelectObject(mem_dc, HGDIOBJ(initials_font.0)) };
        let mut av_rect = RECT {
            left: av_left,
            top: av_top,
            right: av_left + av_size,
            bottom: av_top + av_size,
        };
        draw_single_line_text(
            mem_dc,
            &avatar_initials,
            &mut av_rect,
            (0xff, 0xff, 0xff),
            true,
        );
        let _ = unsafe { SelectObject(mem_dc, old_f) };
    }

    let text_left = av_left + av_size + ((TEXT_GAP_PX as f32) * scale).round() as i32;
    let text_right = (width - ((RIGHT_PAD_PX as f32) * scale).round() as i32).max(text_left + 40);

    let title_font = create_segoe_font((16.0 * scale).round() as i32, FW_SEMIBOLD.0 as i32);
    let _title_font_guard = FontGuard(title_font);
    let old_font = unsafe { SelectObject(mem_dc, HGDIOBJ(title_font.0)) };

    let title_top = (15.0 * scale).round() as i32;
    let title_bottom = (40.0 * scale).round() as i32;
    let (urgency_prefix, rest_title) = split_urgency_prefix(&title);
    let mut cur_left = text_left;
    if let Some(prefix) = urgency_prefix {
        let prefix_w = measure_single_line_width(mem_dc, prefix).min(text_right - cur_left);
        let mut prefix_rect = RECT {
            left: cur_left,
            top: title_top,
            right: cur_left + prefix_w,
            bottom: title_bottom,
        };
        draw_single_line_text(mem_dc, prefix, &mut prefix_rect, pal.urgency, false);
        cur_left = (cur_left + prefix_w).min(text_right);
    }
    let mut title_rect = RECT {
        left: cur_left,
        top: title_top,
        right: text_right,
        bottom: title_bottom,
    };
    draw_single_line_text(mem_dc, rest_title, &mut title_rect, pal.title, false);

    let flat_body = flatten_notification_body(&body);
    if !flat_body.is_empty() {
        let body_font = create_segoe_font((14.0 * scale).round() as i32, FW_NORMAL.0 as i32);
        let _body_font_guard = FontGuard(body_font);
        let _ = unsafe { SelectObject(mem_dc, HGDIOBJ(body_font.0)) };
        let mut body_rect = RECT {
            left: text_left,
            top: (42.0 * scale).round() as i32,
            right: text_right,
            bottom: (65.0 * scale).round() as i32,
        };
        draw_single_line_text(mem_dc, &flat_body, &mut body_rect, pal.body, false);
    }

    let _ = unsafe { SelectObject(mem_dc, old_font) };
    let _ = unsafe { BitBlt(paint_dc, 0, 0, width, height, Some(mem_dc), 0, 0, SRCCOPY) };
    let _ = unsafe { SelectObject(mem_dc, old_bmp) };
    let _ = unsafe { EndPaint(hwnd, &ps) };
}

fn apply_dwm_popup_style(hwnd: HWND, dark_mode: bool) {
    let corner_pref = DWMWCP_ROUND;
    let _ = unsafe {
        DwmSetWindowAttribute(
            hwnd,
            DWMWA_WINDOW_CORNER_PREFERENCE,
            (&corner_pref as *const i32).cast(),
            std::mem::size_of::<i32>() as u32,
        )
    };
    let dark_val = i32::from(dark_mode);
    let _ = unsafe {
        DwmSetWindowAttribute(
            hwnd,
            DWMWA_USE_IMMERSIVE_DARK_MODE,
            (&dark_val as *const i32).cast(),
            std::mem::size_of::<i32>() as u32,
        )
    };
}

fn hide_popup_window(hwnd: HWND, shared: &PopupShared) {
    let _ = unsafe { KillTimer(Some(hwnd), POPUP_TIMER_ID) };
    let _ = unsafe { KillTimer(Some(hwnd), POPUP_ANIM_TIMER_ID) };
    let _ = unsafe { ShowWindow(hwnd, SW_HIDE) };
    if let Ok(mut guard) = shared.state.lock() {
        guard.visible = false;
        guard.hovered = false;
        guard.close_hovered = false;
        guard.close_pressed = false;
        guard.active = None;
        guard.anim_phase = PopupAnimPhase::Idle;
        guard.anim_start = None;
    }
}

fn current_anim_dx(guard: &PopupInnerState) -> i32 {
    match guard.anim_phase {
        PopupAnimPhase::Idle => 0,
        PopupAnimPhase::Entering => {
            let t = guard
                .anim_start
                .map_or(1.0, |s| (s.elapsed().as_secs_f32() * 1000.0 / POPUP_ENTER_MS).clamp(0.0, 1.0));
            popup_enter_offset_and_alpha(t, guard.scale).0
        }
        PopupAnimPhase::Exiting => {
            let t = guard
                .anim_start
                .map_or(1.0, |s| (s.elapsed().as_secs_f32() * 1000.0 / POPUP_EXIT_MS).clamp(0.0, 1.0));
            popup_exit_offset_and_alpha(t, guard.scale).0
        }
    }
}

fn start_exit_animation(hwnd: HWND, shared: &PopupShared) {
    let anim_enabled = super::windows::is_os_animations_enabled();
    let should_animate = if let Ok(mut guard) = shared.state.lock() {
        if !guard.visible {
            return;
        }
        if guard.anim_phase == PopupAnimPhase::Exiting {
            return;
        }
        if !anim_enabled {
            false
        } else {
            let start = match guard.anim_phase {
                PopupAnimPhase::Entering => {
                    let t_in = guard.anim_start.map_or(1.0, |s| {
                        (s.elapsed().as_secs_f32() * 1000.0 / POPUP_ENTER_MS).clamp(0.0, 1.0)
                    });
                    let alpha_norm = (1.0 - (1.0 - t_in).powi(3)).clamp(0.0, 1.0);
                    let t_out = (1.0 - alpha_norm).clamp(0.0, 1.0).cbrt();
                    let back = Duration::from_secs_f32((t_out * POPUP_EXIT_MS) / 1000.0);
                    Instant::now().checked_sub(back).unwrap_or_else(Instant::now)
                }
                _ => Instant::now(),
            };
            guard.anim_phase = PopupAnimPhase::Exiting;
            guard.anim_start = Some(start);
            true
        }
    } else {
        false
    };

    if !should_animate {
        hide_popup_window(hwnd, shared);
        return;
    }

    let _ = unsafe { KillTimer(Some(hwnd), POPUP_TIMER_ID) };
    let _ = unsafe { KillTimer(Some(hwnd), POPUP_ANIM_TIMER_ID) };
    let _ = unsafe { SetTimer(Some(hwnd), POPUP_ANIM_TIMER_ID, POPUP_ANIM_TICK_MS, None) };
}

fn step_popup_animation(hwnd: HWND, shared: &PopupShared) {
    enum StepOutcome {
        KillAnimTimer,
        FinishEnter { x: i32, y: i32 },
        FinishHide,
        ApplyFrame { x: i32, y: i32, alpha: u8 },
    }

    let outcome = if let Ok(mut guard) = shared.state.lock() {
        if !guard.visible {
            guard.anim_phase = PopupAnimPhase::Idle;
            guard.anim_start = None;
            StepOutcome::KillAnimTimer
        } else {
            match guard.anim_phase {
                PopupAnimPhase::Idle => StepOutcome::KillAnimTimer,
                PopupAnimPhase::Entering => {
                    let elapsed_ms = guard
                        .anim_start
                        .map_or(POPUP_ENTER_MS, |s| s.elapsed().as_secs_f32() * 1000.0);
                    let t = (elapsed_ms / POPUP_ENTER_MS).clamp(0.0, 1.0);
                    if t >= 1.0 {
                        let tx = guard.target_x;
                        let ty = guard.target_y;
                        guard.anim_phase = PopupAnimPhase::Idle;
                        guard.anim_start = None;
                        StepOutcome::FinishEnter { x: tx, y: ty }
                    } else {
                        let (dx, alpha) = popup_enter_offset_and_alpha(t, guard.scale);
                        StepOutcome::ApplyFrame {
                            x: guard.target_x + dx,
                            y: guard.target_y,
                            alpha,
                        }
                    }
                }
                PopupAnimPhase::Exiting => {
                    let elapsed_ms = guard
                        .anim_start
                        .map_or(POPUP_EXIT_MS, |s| s.elapsed().as_secs_f32() * 1000.0);
                    let t = (elapsed_ms / POPUP_EXIT_MS).clamp(0.0, 1.0);
                    if t >= 1.0 {
                        StepOutcome::FinishHide
                    } else {
                        let (dx, alpha) = popup_exit_offset_and_alpha(t, guard.scale);
                        StepOutcome::ApplyFrame {
                            x: guard.target_x + dx,
                            y: guard.target_y,
                            alpha,
                        }
                    }
                }
            }
        }
    } else {
        StepOutcome::KillAnimTimer
    };

    let apply_pos_and_alpha = |x: i32, y: i32, alpha: u8| {
        let _ = unsafe { SetLayeredWindowAttributes(hwnd, COLORREF(0), alpha, LWA_ALPHA) };
        let _ = unsafe {
            SetWindowPos(
                hwnd,
                None,
                x,
                y,
                0,
                0,
                SWP_NOACTIVATE | SWP_NOSIZE | SWP_NOZORDER,
            )
        };
    };

    match outcome {
        StepOutcome::KillAnimTimer => {
            let _ = unsafe { KillTimer(Some(hwnd), POPUP_ANIM_TIMER_ID) };
        }
        StepOutcome::FinishEnter { x, y } => {
            apply_pos_and_alpha(x, y, 255);
            let _ = unsafe { KillTimer(Some(hwnd), POPUP_ANIM_TIMER_ID) };
        }
        StepOutcome::FinishHide => {
            hide_popup_window(hwnd, shared);
        }
        StepOutcome::ApplyFrame { x, y, alpha } => {
            apply_pos_and_alpha(x, y, alpha);
        }
    }
}

fn handle_show_popup(hwnd: HWND, shared: &PopupShared) {
    let payload_opt = shared.state.lock().ok().and_then(|mut g| g.pending.take());
    let Some(payload) = payload_opt else {
        return;
    };

    let (work_area, dpi) = query_primary_work_area_and_dpi(hwnd);
    shared.dpi.store(dpi, Ordering::Release);
    let (x, y, w, h, scale) = compute_popup_rect(work_area, dpi);
    let av_diameter = ((AVATAR_SIZE_PX as f32) * scale).round() as i32;
    let decoded_avatar = payload
        .avatar_path
        .as_deref()
        .and_then(|p| decode_circle_avatar(p, av_diameter));
    let initials = initial_avatar_text(&payload.title);
    let fallback_rgb = fallback_avatar_rgb(&payload.title);
    let anim_enabled = super::windows::is_os_animations_enabled();

    if let Ok(mut guard) = shared.state.lock() {
        guard.active = Some(payload);
        guard.avatar = decoded_avatar;
        guard.avatar_initials = initials;
        guard.avatar_fallback_rgb = fallback_rgb;
        guard.width = w;
        guard.height = h;
        guard.scale = scale;
        guard.target_x = x;
        guard.target_y = y;
        guard.visible = true;
        guard.close_hovered = false;
        guard.close_pressed = false;
        if anim_enabled {
            guard.anim_phase = PopupAnimPhase::Entering;
            guard.anim_start = Some(Instant::now());
        } else {
            guard.anim_phase = PopupAnimPhase::Idle;
            guard.anim_start = None;
        }
    }

    apply_dwm_popup_style(hwnd, shared.dark_mode.load(Ordering::Acquire));
    let _ = unsafe { KillTimer(Some(hwnd), POPUP_ANIM_TIMER_ID) };
    if anim_enabled {
        let (dx0, alpha0) = popup_enter_offset_and_alpha(0.0, scale);
        let _ = unsafe { SetLayeredWindowAttributes(hwnd, COLORREF(0), alpha0, LWA_ALPHA) };
        let _ = unsafe {
            SetWindowPos(
                hwnd,
                Some(HWND_TOPMOST),
                x + dx0,
                y,
                w,
                h,
                SWP_NOACTIVATE | SWP_SHOWWINDOW,
            )
        };
        let _ = unsafe { SetTimer(Some(hwnd), POPUP_ANIM_TIMER_ID, POPUP_ANIM_TICK_MS, None) };
    } else {
        let _ = unsafe { SetLayeredWindowAttributes(hwnd, COLORREF(0), 255, LWA_ALPHA) };
        let _ = unsafe {
            SetWindowPos(
                hwnd,
                Some(HWND_TOPMOST),
                x,
                y,
                w,
                h,
                SWP_NOACTIVATE | SWP_SHOWWINDOW,
            )
        };
    }
    let _ = unsafe { KillTimer(Some(hwnd), POPUP_TIMER_ID) };
    let _ = unsafe { SetTimer(Some(hwnd), POPUP_TIMER_ID, POPUP_AUTO_HIDE_MS, None) };
    let _ = unsafe { InvalidateRect(Some(hwnd), None, false) };
}

fn reposition_visible_popup(hwnd: HWND, shared: &PopupShared) {
    let is_visible = shared.state.lock().map(|g| g.visible).unwrap_or(false);
    if !is_visible {
        return;
    }
    let (work_area, dpi) = query_primary_work_area_and_dpi(hwnd);
    shared.dpi.store(dpi, Ordering::Release);
    let (x, y, w, h, scale) = compute_popup_rect(work_area, dpi);
    let dx = if let Ok(mut guard) = shared.state.lock() {
        guard.target_x = x;
        guard.target_y = y;
        guard.width = w;
        guard.height = h;
        guard.scale = scale;
        current_anim_dx(&guard)
    } else {
        0
    };
    let _ = unsafe {
        SetWindowPos(
            hwnd,
            Some(HWND_TOPMOST),
            x + dx,
            y,
            w,
            h,
            SWP_NOACTIVATE | SWP_SHOWWINDOW,
        )
    };
    let _ = unsafe { InvalidateRect(Some(hwnd), None, false) };
}

fn lookup_popup_shared(hwnd: HWND) -> Option<Arc<PopupShared>> {
    popup_instances()
        .lock()
        .ok()
        .and_then(|map| map.get(&(hwnd.0 as isize)).cloned())
}

fn signed_mouse_coords(lparam: LPARAM) -> (i32, i32) {
    let raw = lparam.0 as usize;
    let x = i32::from((raw & 0xFFFF) as u16 as i16);
    let y = i32::from(((raw >> 16) & 0xFFFF) as u16 as i16);
    (x, y)
}

unsafe extern "system" fn popup_wnd_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    match msg {
        WM_ERASEBKGND => LRESULT(1),
        WM_MOUSEACTIVATE => LRESULT(MA_NOACTIVATE as isize),
        WM_SETCURSOR => {
            if (lparam.0 as usize & 0xFFFF) as u32 == HTCLIENT
                && let Ok(cursor) = unsafe { LoadCursorW(None, IDC_HAND) }
            {
                let _ = unsafe { SetCursor(Some(cursor)) };
                return LRESULT(1);
            }
            unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
        }
        WM_APP_POPUP_SHOW => {
            if let Some(shared) = lookup_popup_shared(hwnd) {
                handle_show_popup(hwnd, &shared);
            }
            LRESULT(0)
        }
        WM_APP_POPUP_HIDE => {
            if let Some(shared) = lookup_popup_shared(hwnd) {
                start_exit_animation(hwnd, &shared);
            }
            LRESULT(0)
        }
        WM_APP_POPUP_THEME => {
            if let Some(shared) = lookup_popup_shared(hwnd) {
                apply_dwm_popup_style(hwnd, shared.dark_mode.load(Ordering::Acquire));
                let _ = unsafe { InvalidateRect(Some(hwnd), None, false) };
            }
            LRESULT(0)
        }
        WM_APP_POPUP_QUIT | WM_CLOSE => {
            let _ = unsafe { KillTimer(Some(hwnd), POPUP_TIMER_ID) };
            let _ = unsafe { KillTimer(Some(hwnd), POPUP_ANIM_TIMER_ID) };
            let _ = unsafe { DestroyWindow(hwnd) };
            LRESULT(0)
        }
        WM_PAINT => {
            if let Some(shared) = lookup_popup_shared(hwnd) {
                paint_popup(hwnd, &shared);
                LRESULT(0)
            } else {
                unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
            }
        }
        WM_MOUSEMOVE => {
            if let Some(shared) = lookup_popup_shared(hwnd) {
                let (x, y) = signed_mouse_coords(lparam);
                let mut need_track = false;
                let mut close_changed = false;
                let mut restart_enter_anim = false;
                if let Ok(mut guard) = shared.state.lock() {
                    if !guard.hovered {
                        guard.hovered = true;
                        need_track = true;
                    }
                    if guard.anim_phase == PopupAnimPhase::Exiting {
                        let t_out = guard.anim_start.map_or(0.0, |s| {
                            (s.elapsed().as_secs_f32() * 1000.0 / POPUP_EXIT_MS).clamp(0.0, 1.0)
                        });
                        let t_in = (1.0 - t_out).clamp(0.0, 1.0);
                        let back = Duration::from_secs_f32((t_in * POPUP_ENTER_MS) / 1000.0);
                        guard.anim_phase = PopupAnimPhase::Entering;
                        guard.anim_start =
                            Some(Instant::now().checked_sub(back).unwrap_or_else(Instant::now));
                        restart_enter_anim = true;
                    }
                    let over_close = is_point_in_close_button(
                        x,
                        y,
                        guard.width,
                        guard.height,
                        guard.scale,
                    );
                    if over_close != guard.close_hovered {
                        guard.close_hovered = over_close;
                        close_changed = true;
                    }
                    if !over_close && guard.close_pressed {
                        guard.close_pressed = false;
                        close_changed = true;
                    }
                }
                if need_track {
                    let _ = unsafe { KillTimer(Some(hwnd), POPUP_TIMER_ID) };
                    let mut tme = TRACKMOUSEEVENT {
                        cbSize: u32::try_from(std::mem::size_of::<TRACKMOUSEEVENT>()).unwrap_or(24),
                        dwFlags: TME_LEAVE,
                        hwndTrack: hwnd,
                        dwHoverTime: 0,
                    };
                    let _ = unsafe { TrackMouseEvent(&mut tme) };
                }
                if restart_enter_anim {
                    let _ = unsafe { KillTimer(Some(hwnd), POPUP_TIMER_ID) };
                    let _ = unsafe { KillTimer(Some(hwnd), POPUP_ANIM_TIMER_ID) };
                    let _ = unsafe {
                        SetTimer(Some(hwnd), POPUP_ANIM_TIMER_ID, POPUP_ANIM_TICK_MS, None)
                    };
                }
                if close_changed {
                    let _ = unsafe { InvalidateRect(Some(hwnd), None, false) };
                }
            }
            LRESULT(0)
        }
        WM_MOUSELEAVE_MSG => {
            if let Some(shared) = lookup_popup_shared(hwnd) {
                let mut was_visible = false;
                let mut need_redraw = false;
                if let Ok(mut guard) = shared.state.lock() {
                    guard.hovered = false;
                    if guard.close_hovered {
                        guard.close_hovered = false;
                        need_redraw = true;
                    }
                    if guard.close_pressed {
                        guard.close_pressed = false;
                        need_redraw = true;
                    }
                    was_visible = guard.visible;
                }
                if was_visible {
                    let _ = unsafe { KillTimer(Some(hwnd), POPUP_TIMER_ID) };
                    let _ = unsafe {
                        SetTimer(Some(hwnd), POPUP_TIMER_ID, POPUP_HOVER_RESUME_MS, None)
                    };
                }
                if need_redraw {
                    let _ = unsafe { InvalidateRect(Some(hwnd), None, false) };
                }
            }
            LRESULT(0)
        }
        WM_LBUTTONDOWN => {
            if let Some(shared) = lookup_popup_shared(hwnd) {
                let (x, y) = signed_mouse_coords(lparam);
                let mut need_redraw = false;
                if let Ok(mut guard) = shared.state.lock() {
                    let over_close = is_point_in_close_button(
                        x,
                        y,
                        guard.width,
                        guard.height,
                        guard.scale,
                    );
                    if over_close != guard.close_pressed {
                        guard.close_pressed = over_close;
                        need_redraw = true;
                    }
                }
                if need_redraw {
                    let _ = unsafe { InvalidateRect(Some(hwnd), None, false) };
                }
            }
            LRESULT(0)
        }
        WM_LBUTTONUP => {
            if let Some(shared) = lookup_popup_shared(hwnd) {
                let (x, y) = signed_mouse_coords(lparam);
                let (clicked_close, action_opt) = if let Ok(mut guard) = shared.state.lock() {
                    let close_hit = is_point_in_close_button(
                        x,
                        y,
                        guard.width,
                        guard.height,
                        guard.scale,
                    );
                    let action = guard.active.as_ref().map(|p| p.click_action.clone());
                    guard.visible = false;
                    guard.hovered = false;
                    guard.close_hovered = false;
                    guard.close_pressed = false;
                    guard.active = None;
                    guard.anim_phase = PopupAnimPhase::Idle;
                    guard.anim_start = None;
                    (close_hit, action)
                } else {
                    (false, None)
                };
                let _ = unsafe { KillTimer(Some(hwnd), POPUP_TIMER_ID) };
                let _ = unsafe { KillTimer(Some(hwnd), POPUP_ANIM_TIMER_ID) };
                let _ = unsafe { ShowWindow(hwnd, SW_HIDE) };

                if !clicked_close && let Some(action) = action_opt {
                    match action {
                        PopupClickAction::FocusThread {
                            thread_id,
                            thread_type,
                        } => {
                            super::enqueue_toast_action(ToastAction::FocusThread {
                                thread_id,
                                thread_type,
                            });
                        }
                        PopupClickAction::OpenFriendRequests => {
                            super::enqueue_toast_action(ToastAction::OpenFriendRequests);
                        }
                        PopupClickAction::ShowWindow => {}
                    }
                    super::windows::trigger_show_main_window();
                }
            }
            LRESULT(0)
        }
        WM_RBUTTONUP => {
            if let Some(shared) = lookup_popup_shared(hwnd) {
                start_exit_animation(hwnd, &shared);
            }
            LRESULT(0)
        }
        WM_TIMER => {
            if let Some(shared) = lookup_popup_shared(hwnd) {
                if wparam.0 == POPUP_TIMER_ID {
                    start_exit_animation(hwnd, &shared);
                } else if wparam.0 == POPUP_ANIM_TIMER_ID {
                    step_popup_animation(hwnd, &shared);
                }
            }
            LRESULT(0)
        }
        WM_DISPLAYCHANGE | WM_DPICHANGED => {
            if let Some(shared) = lookup_popup_shared(hwnd) {
                reposition_visible_popup(hwnd, &shared);
            }
            LRESULT(0)
        }
        WM_DESTROY => {
            if let Ok(mut map) = popup_instances().lock() {
                map.remove(&(hwnd.0 as isize));
            }
            unsafe { PostQuitMessage(0) };
            LRESULT(0)
        }
        _ => unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) },
    }
}

fn run_popup_message_loop(shared: Arc<PopupShared>, ready_tx: mpsc::SyncSender<bool>) {
    let hinstance: windows::Win32::Foundation::HINSTANCE = unsafe { GetModuleHandleW(None) }
        .map(Into::into)
        .unwrap_or_default();
    let class_name = w!("ZaloRustNotifyPopupClass");
    let wc = WNDCLASSEXW {
        cbSize: u32::try_from(std::mem::size_of::<WNDCLASSEXW>()).unwrap_or(0),
        style: CS_HREDRAW | CS_VREDRAW,
        lpfnWndProc: Some(popup_wnd_proc),
        hInstance: hinstance,
        lpszClassName: PCWSTR(class_name.as_ptr()),
        ..Default::default()
    };
    unsafe {
        let _ = RegisterClassExW(&wc);
    }

    let hwnd = match unsafe {
        CreateWindowExW(
            WS_EX_TOPMOST | WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE | WS_EX_LAYERED,
            class_name,
            w!("Zalo Notification"),
            WS_POPUP | WS_CLIPSIBLINGS | WS_CLIPCHILDREN,
            0,
            0,
            POPUP_BASE_W,
            POPUP_BASE_H,
            None,
            None,
            Some(hinstance),
            None,
        )
    } {
        Ok(h) => h,
        Err(_) => {
            let _ = ready_tx.send(false);
            return;
        }
    };

    shared.hwnd.store(hwnd.0 as isize, Ordering::Release);
    if let Ok(mut map) = popup_instances().lock() {
        map.insert(hwnd.0 as isize, Arc::clone(&shared));
    }
    apply_dwm_popup_style(hwnd, shared.dark_mode.load(Ordering::Acquire));
    let _ = unsafe { SetLayeredWindowAttributes(hwnd, COLORREF(0), 255, LWA_ALPHA) };
    let _ = ready_tx.send(true);

    let mut msg = MSG::default();
    loop {
        let res = unsafe { GetMessageW(&mut msg, None, 0, 0) }.0;
        if res <= 0 {
            break;
        }
        let _ = unsafe { TranslateMessage(&msg) };
        let _ = unsafe { DispatchMessageW(&msg) };
    }

    shared.hwnd.store(0, Ordering::Release);
    if let Ok(mut map) = popup_instances().lock() {
        map.remove(&(hwnd.0 as isize));
    }
}

#[cfg(test)]
mod tests {
    use super::{
        DARK_POPUP_PALETTE, POPUP_BASE_H, POPUP_BASE_W, composite_circle_avatar, compute_popup_rect,
        decode_circle_avatar, fill_background_and_border, flatten_notification_body,
        is_point_in_close_button, popup_enter_offset_and_alpha, popup_exit_offset_and_alpha,
        split_urgency_prefix,
    };
    use windows::Win32::Foundation::RECT;

    #[test]
    fn compute_popup_rect_anchors_bottom_right_above_taskbar_across_dpis() {
        let work_area = RECT {
            left: 0,
            top: 0,
            right: 1920,
            bottom: 1032,
        };
        let (x1, y1, w1, h1, s1) = compute_popup_rect(work_area, 96);
        assert_eq!((w1, h1, s1), (POPUP_BASE_W, POPUP_BASE_H, 1.0));
        assert_eq!(x1, 1920 - POPUP_BASE_W - 8);
        assert_eq!(y1, 1032 - POPUP_BASE_H - 8);

        let (x150, y150, w150, h150, s150) = compute_popup_rect(work_area, 144);
        assert!((s150 - 1.5).abs() < 0.01);
        assert_eq!((w150, h150), (528, 123));
        assert_eq!(x150, 1920 - 528 - 12);
        assert_eq!(y150, 1032 - 123 - 12);
    }

    #[test]
    fn split_urgency_prefix_and_flatten_body_handle_vietnamese_and_multiline() {
        assert_eq!(
            split_urgency_prefix("Khẩn cấp - Nhóm: Dự án"),
            (Some("Khẩn cấp - "), "Nhóm: Dự án")
        );
        assert_eq!(
            split_urgency_prefix("Important - Minh"),
            (Some("Important - "), "Minh")
        );
        assert_eq!(
            split_urgency_prefix("Nhân Nguyễn"),
            (None, "Nhân Nguyễn")
        );

        assert_eq!(
            flatten_notification_body("Dòng 1\r\n  Dòng 2\n\tDòng 3  "),
            "Dòng 1 Dòng 2 Dòng 3"
        );
    }

    #[test]
    fn close_button_hit_test_distinguishes_close_from_card_body() {
        assert!(is_point_in_close_button(
            POPUP_BASE_W - 10,
            10,
            POPUP_BASE_W,
            POPUP_BASE_H,
            1.0
        ));
        assert!(!is_point_in_close_button(
            120,
            40,
            POPUP_BASE_W,
            POPUP_BASE_H,
            1.0
        ));
    }

    #[test]
    fn render_circle_avatar_composites_smooth_circle_into_bgra() {
        let w = 80i32;
        let h = 80i32;
        let mut buf = vec![0u8; (w as usize) * (h as usize) * 4];
        fill_background_and_border(&mut buf, w, h, DARK_POPUP_PALETTE);
        composite_circle_avatar(
            &mut buf,
            (w, h),
            (14, 14, 52),
            None,
            (0x00, 0x68, 0xff),
            DARK_POPUP_PALETTE.border,
        );
        let center_idx = (40usize * (w as usize) + 40usize) * 4;
        assert_eq!(
            (buf[center_idx + 2], buf[center_idx + 1], buf[center_idx]),
            (0x00, 0x68, 0xff)
        );
        let corner_idx = (2usize * (w as usize) + 2usize) * 4;
        assert_eq!(
            (buf[corner_idx + 2], buf[corner_idx + 1], buf[corner_idx]),
            DARK_POPUP_PALETTE.bg
        );
    }

    #[test]
    fn popup_enter_and_exit_offsets_and_alphas_follow_cubic_curves_and_scale() {
        assert_eq!(popup_enter_offset_and_alpha(0.0, 1.0), (24, 0));
        assert_eq!(popup_enter_offset_and_alpha(-0.5, 1.0), (24, 0));
        assert_eq!(popup_enter_offset_and_alpha(1.0, 1.0), (0, 255));
        assert_eq!(popup_enter_offset_and_alpha(1.5, 1.5), (0, 255));
        assert_eq!(popup_enter_offset_and_alpha(0.0, 1.5), (36, 0));

        let (mid_enter_dx, mid_enter_alpha) = popup_enter_offset_and_alpha(0.5, 1.0);
        assert_eq!(mid_enter_dx, 3);
        assert!(mid_enter_alpha >= 220);

        assert_eq!(popup_exit_offset_and_alpha(0.0, 1.0), (0, 255));
        assert_eq!(popup_exit_offset_and_alpha(-0.5, 1.0), (0, 255));
        assert_eq!(popup_exit_offset_and_alpha(1.0, 1.0), (14, 0));
        assert_eq!(popup_exit_offset_and_alpha(1.5, 1.5), (21, 0));

        let (mid_exit_dx, mid_exit_alpha) = popup_exit_offset_and_alpha(0.5, 1.0);
        assert_eq!(mid_exit_dx, 2);
        assert!(mid_exit_alpha >= 220);
    }

    #[test]
    fn decode_circle_avatar_loads_extensionless_cache_files() {
        let base = std::env::temp_dir().join(format!(
            "zalorust_extless_avatar_{}",
            std::process::id()
        ));
        let _ = std::fs::create_dir_all(&base);
        let png_path = base.join("0123456789abcdef0123456789abcdef");
        let jpg_path = base.join("fedcba9876543210fedcba9876543210");

        let mut png_bytes = Vec::new();
        let png_img = image::RgbaImage::from_pixel(8, 8, image::Rgba([20, 120, 240, 255]));
        png_img
            .write_to(&mut std::io::Cursor::new(&mut png_bytes), image::ImageFormat::Png)
            .expect("encode png");
        std::fs::write(&png_path, &png_bytes).expect("write extensionless png");

        let mut jpg_bytes = Vec::new();
        let jpg_img = image::RgbImage::from_pixel(8, 8, image::Rgb([230, 80, 40]));
        jpg_img
            .write_to(&mut std::io::Cursor::new(&mut jpg_bytes), image::ImageFormat::Jpeg)
            .expect("encode jpeg");
        std::fs::write(&jpg_path, &jpg_bytes).expect("write extensionless jpeg");

        let decoded_png =
            decode_circle_avatar(&png_path, 52).expect("decode extensionless png avatar");
        assert_eq!(decoded_png.diameter, 52);
        assert_eq!(decoded_png.rgba.len(), 52 * 52 * 4);
        let center = (26 * 52 + 26) * 4;
        assert_eq!(decoded_png.rgba[center], 20);
        assert_eq!(decoded_png.rgba[center + 1], 120);
        assert_eq!(decoded_png.rgba[center + 2], 240);
        assert_eq!(decoded_png.rgba[center + 3], 255);

        let decoded_jpg =
            decode_circle_avatar(&jpg_path, 52).expect("decode extensionless jpeg avatar");
        assert_eq!(decoded_jpg.diameter, 52);
        assert_eq!(decoded_jpg.rgba.len(), 52 * 52 * 4);
        assert!(decoded_jpg.rgba[center] > 180);
        assert!(decoded_jpg.rgba[center + 1] < 130);
        assert!(decoded_jpg.rgba[center + 2] < 90);
        assert_eq!(decoded_jpg.rgba[center + 3], 255);

        let _ = std::fs::remove_file(&png_path);
        let _ = std::fs::remove_file(&jpg_path);
        let _ = std::fs::remove_dir(&base);
    }
}
