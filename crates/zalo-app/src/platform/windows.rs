use std::collections::{HashMap, HashSet, VecDeque};
use std::ffi::OsString;
use std::io::{Cursor, Read};
use std::os::windows::ffi::OsStringExt;
use std::os::windows::process::CommandExt;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicI32, AtomicIsize, AtomicU32, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock, mpsc};
use std::thread::JoinHandle;
use std::time::{Duration, UNIX_EPOCH};

use anyhow::{Context, Result, anyhow};
use image::{ExtendedColorType, ImageEncoder, ImageFormat, RgbaImage};
use windows::Data::Xml::Dom::XmlDocument;
use windows::Foundation::{IPropertyValue, TypedEventHandler};
use windows::UI::Notifications::{
    ToastActivatedEventArgs, ToastNotification, ToastNotificationManager,
};
use windows::Win32::Foundation::{
    CLASS_E_NOAGGREGATION, CloseHandle, DRAGDROP_S_CANCEL, DRAGDROP_S_DROP,
    DRAGDROP_S_USEDEFAULTCURSORS, ERROR_ALREADY_EXISTS, ERROR_FILE_NOT_FOUND, ERROR_SUCCESS,
    E_POINTER, GetLastError, GlobalFree, HANDLE, HGLOBAL, HWND, LPARAM, LRESULT, POINT,
    PROPERTYKEY, RECT, RPC_E_CHANGED_MODE, S_FALSE, S_OK, TRUE, WPARAM,
};
use windows::Win32::Globalization::{
    CORRECTIVE_ACTION_GET_SUGGESTIONS, CORRECTIVE_ACTION_NONE, CORRECTIVE_ACTION_REPLACE,
    IEnumSpellingError, ISpellCheckerFactory, ISpellingError, SpellCheckerFactory,
};
use windows::Win32::Graphics::Dwm::{
    DWM_BB_ENABLE, DWM_BLURBEHIND, DWMSBT_NONE, DWMSBT_TRANSIENTWINDOW, DWMWA_SYSTEMBACKDROP_TYPE,
    DWMWA_USE_IMMERSIVE_DARK_MODE, DWMWINDOWATTRIBUTE, DwmEnableBlurBehindWindow,
    DwmExtendFrameIntoClientArea, DwmSetWindowAttribute,
};
use windows::Win32::Graphics::Gdi::{
    BI_BITFIELDS, BI_RGB, BITMAP, BITMAPINFO, BITMAPINFOHEADER, BITMAPV5HEADER, CreateBitmap,
    CreateCompatibleDC, CreateDIBSection, DIB_RGB_COLORS, DeleteDC, DeleteObject,
    EnumDisplayMonitors, GdiFlush, GetDC, GetDIBits, GetDeviceCaps, GetMonitorInfoW, GetObjectW,
    HBITMAP, HDC, HGDIOBJ, HMONITOR, LOGPIXELSX, MONITORINFO, ReleaseDC, SelectObject,
};
use windows::Win32::Networking::WinHttp::{
    WINHTTP_ACCESS_TYPE_NAMED_PROXY, WINHTTP_ACCESS_TYPE_NO_PROXY, WINHTTP_AUTO_DETECT_TYPE_DHCP,
    WINHTTP_AUTO_DETECT_TYPE_DNS_A, WINHTTP_AUTOPROXY_AUTO_DETECT, WINHTTP_AUTOPROXY_CONFIG_URL,
    WINHTTP_AUTOPROXY_OPTIONS, WINHTTP_CURRENT_USER_IE_PROXY_CONFIG, WINHTTP_PROXY_INFO,
    WinHttpCloseHandle, WinHttpGetIEProxyConfigForCurrentUser, WinHttpGetProxyForUrl, WinHttpOpen,
};
use windows::Win32::System::Com::StructuredStorage::{
    PROPVARIANT, PROPVARIANT_0, PROPVARIANT_0_0, PROPVARIANT_0_0_0, PropVariantClear,
};
use windows::Win32::System::Com::{
    CLSCTX_INPROC_SERVER, CLSCTX_LOCAL_SERVER, COINIT_APARTMENTTHREADED, COINIT_MULTITHREADED,
    CoCreateInstance, CoInitializeEx, CoRegisterClassObject, CoRevokeClassObject, CoTaskMemAlloc,
    CoTaskMemFree, CoUninitialize, IClassFactory, IClassFactory_Impl, IDataObject, IEnumString,
    IPersistFile, REGCLS_MULTIPLEUSE, STGM_READ,
};
use windows::Win32::System::DataExchange::{
    COPYDATASTRUCT, CloseClipboard, EmptyClipboard, GetClipboardData, OpenClipboard,
    RegisterClipboardFormatW, SetClipboardData,
};
use windows::Win32::System::LibraryLoader::{GetModuleHandleW, GetProcAddress, LoadLibraryW};
use windows::Win32::System::Memory::{
    GMEM_MOVEABLE, GetProcessHeaps, GlobalAlloc, GlobalLock, GlobalSize, GlobalUnlock, HEAP_NONE,
    HeapCompact, SETPROCESSWORKINGSETSIZEEX_FLAGS, SetProcessWorkingSetSizeEx,
};
use windows::Win32::System::Ole::{
    CF_DIB, CF_DIBV5, CF_HDROP, CF_UNICODETEXT, DROPEFFECT, DROPEFFECT_COPY, DROPEFFECT_NONE,
    DoDragDrop, IDropSource, IDropSource_Impl, OleInitialize, OleUninitialize,
};
use windows::Win32::System::Registry::{
    HKEY, HKEY_CURRENT_USER, KEY_READ, KEY_SET_VALUE, REG_DWORD, REG_EXPAND_SZ,
    REG_OPTION_NON_VOLATILE, REG_SZ, REG_VALUE_TYPE, RegCloseKey, RegCreateKeyExW,
    RegDeleteTreeW, RegDeleteValueW, RegOpenKeyExW, RegQueryValueExW, RegSetValueExW,
};
use windows::Win32::System::SystemServices::{MK_LBUTTON, MODIFIERKEYS_FLAGS};
use windows::Win32::System::Threading::{
    AttachThreadInput, CreateMutexW, GetCurrentProcess, GetCurrentProcessId, GetCurrentThreadId,
    OpenProcess, PROCESS_NAME_WIN32, PROCESS_QUERY_LIMITED_INFORMATION, QueryFullProcessImageNameW,
};
use windows::Win32::System::Variant::{VT_CLSID, VT_LPWSTR};
use windows::Win32::UI::Accessibility::{HCF_HIGHCONTRASTON, HIGHCONTRASTW};
use windows::Win32::UI::Controls::MARGINS;
use windows::Win32::UI::HiDpi::{GetDpiForMonitor, GetDpiForWindow, MDT_EFFECTIVE_DPI};
use windows::Win32::UI::Input::KeyboardAndMouse::{
    HOT_KEY_MODIFIERS, MOD_ALT, MOD_CONTROL, MOD_NOREPEAT, RegisterHotKey, UnregisterHotKey,
};
use windows::Win32::UI::Notifications::{
    INotificationActivationCallback, INotificationActivationCallback_Impl,
    NOTIFICATION_USER_INPUT_DATA,
};
use windows::Win32::UI::Shell::Common::{IObjectArray, IObjectCollection, ITEMIDLIST};
use windows::Win32::UI::Shell::PropertiesSystem::IPropertyStore;
use windows::Win32::UI::Shell::{
    DROPFILES, DestinationList, DragQueryFileW, EnumerableObjectCollection, FOLDERID_Fonts,
    FOLDERID_Programs, FOLDERID_Recent, GPFIDL_DEFAULT, HDROP, ICustomDestinationList,
    ILFindLastID, ILFree, IShellFolder, IShellLinkW, ITaskbarList3, KF_FLAG_DEFAULT, NIF_ICON,
    NIF_INFO, NIF_MESSAGE, NIF_TIP, NIIF_INFO, NIIF_NOSOUND, NIM_ADD, NIM_DELETE, NIM_MODIFY,
    NIN_BALLOONHIDE, NIN_BALLOONTIMEOUT, NIN_BALLOONUSERCLICK, NOTIFYICONDATAW, SHBindToParent,
    SHCNE_ASSOCCHANGED, SHCNF_IDLIST, SHChangeNotify, SHGetKnownFolderPath, SHGetPathFromIDListEx,
    SHParseDisplayName, SetCurrentProcessExplicitAppUserModelID, Shell_NotifyIconW, ShellLink,
    TBPF_NOPROGRESS, TBPF_NORMAL, TBPF_PAUSED, TaskbarList,
};
use windows::Win32::UI::WindowsAndMessaging::{
    AllowSetForegroundWindow, AppendMenuW, BringWindowToTop, CreateIconFromResourceEx,
    CreateIconIndirect, CreatePopupMenu, CreateWindowExW, DI_NORMAL, DefWindowProcW, DestroyIcon,
    DestroyMenu, DestroyWindow, DispatchMessageW, DrawIconEx, EnumThreadWindows, EnumWindows,
    FLASHW_ALL, FLASHW_STOP, FLASHW_TIMERNOFG, FLASHWINFO, FlashWindowEx, GW_OWNER, GetClassNameW,
    GetCursorPos, GetForegroundWindow, GetIconInfo, GetMessageW, GetWindow, GetWindowTextW,
    GetWindowThreadProcessId, HICON, HWND_MESSAGE, ICONINFO, IDI_APPLICATION, IsIconic, IsWindow,
    IsWindowVisible, LR_DEFAULTCOLOR, LoadIconW,
    MF_CHECKED, MF_SEPARATOR, MF_STRING, MF_UNCHECKED, MONITORINFOF_PRIMARY, MSG, PostMessageW,
    PostQuitMessage, RegisterClassExW, RegisterWindowMessageW, SMTO_ABORTIFHUNG,
    SPI_GETCLIENTAREAANIMATION, SPI_GETHIGHCONTRAST, SW_HIDE, SW_RESTORE, SW_SHOW, SWP_FRAMECHANGED, SWP_NOACTIVATE,
    SWP_NOMOVE, SWP_NOSIZE, SWP_NOZORDER, SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS,
    SendMessageTimeoutW, SetForegroundWindow, SetWindowDisplayAffinity, SetWindowPos, ShowWindow,
    SystemParametersInfoW, TPM_BOTTOMALIGN, TPM_NONOTIFY, TPM_RETURNCMD, TPM_RIGHTBUTTON,
    TrackPopupMenu, TranslateMessage, WDA_EXCLUDEFROMCAPTURE, WDA_NONE, WINDOW_EX_STYLE, WM_CLOSE,
    WM_CONTEXTMENU, WM_COPYDATA, WM_DESTROY, WM_GETTEXT, WM_HOTKEY, WM_LBUTTONDBLCLK,
    WM_LBUTTONUP, WM_NULL, WM_RBUTTONUP, WM_USER, WNDCLASSEXW, WS_OVERLAPPED,
};
use windows::core::{
    BOOL, GUID, HSTRING, IInspectable, IUnknown, Interface, PCSTR, PCWSTR, PWSTR, w,
};
use zalo_proto::models::OutgoingStyle;

use super::{
    ClipboardExcelPayload, RecentOsFile, WindowGeometry, looks_like_tabular_clipboard_text,
    parse_winhttp_proxy_list,
};
pub use super::{
    DragOutOutcome, SpellErrorSpan, ToastAction, TrayEvent, build_cf_html_clipboard_payload,
    build_rtf_from_plain_text, decode_rtf_plain_text, enqueue_toast_action,
    is_main_zalo_window_title, parse_cf_html_to_rich_text, parse_launch_action_args,
    parse_toast_activation_args, poll_toast_actions, render_taskbar_badge_bgra,
};
use crate::theme::{FONT_BOLD, FONT_SEMIBOLD};

const TRAY_ICON_ID: u32 = 0x5A41_4C4F;
const WM_TRAY_ICON: u32 = WM_USER + 0x41;
const WM_TRAY_SYNC: u32 = WM_USER + 0x42;
const WM_TRAY_SHOW_WINDOW: u32 = WM_USER + 0x43;
const WM_TRAY_UPDATE_HOTKEY: u32 = WM_USER + 0x44;
const WM_TRAY_UPDATE_TOGGLE_HOTKEY: u32 = WM_USER + 0x45;
const WM_POWERBROADCAST: u32 = 0x0218;
const PBT_APMSUSPEND: usize = 0x04;
const PBT_APMRESUMESUSPEND: usize = 0x07;
const PBT_APMRESUMEAUTOMATIC: usize = 0x12;
const WM_WTSSESSION_CHANGE: u32 = 0x02B1;
const WTS_SESSION_LOCK: usize = 0x07;
const NOTIFY_FOR_THIS_SESSION: u32 = 0;
const TRAY_SHOW_MAGIC: usize = 0x5A41_4C4F;
const COPYDATA_LAUNCH_ACTIONS_MAGIC: usize = 0x5A4C_4143;
const HOTKEY_ID_SCREENSHOT: i32 = 0x5A53;
const HOTKEY_ID_TOGGLE_WINDOW: i32 = 0x5A54;
const MAX_TRACKED_BALLOONS: usize = 16;
const MAX_ACTIVE_TOASTS: usize = 16;
const ZALO_TOAST_AUMID: &str = "ZaloRust.Desktop";
const PKEY_TITLE: PROPERTYKEY = PROPERTYKEY {
    fmtid: GUID::from_u128(0xf29f85e0_4ff9_1068_ab91_08002b27b3d9),
    pid: 2,
};
const PKEY_APP_USER_MODEL_ID: PROPERTYKEY = PROPERTYKEY {
    fmtid: GUID::from_u128(0x9f4c2855_9f79_4b39_a8d0_e1d42de1d5f3),
    pid: 5,
};
const PKEY_APP_USER_MODEL_TOAST_ACTIVATOR_CLSID: PROPERTYKEY = PROPERTYKEY {
    fmtid: GUID::from_u128(0x9f4c2855_9f79_4b39_a8d0_e1d42de1d5f3),
    pid: 26,
};
const ZALO_TOAST_ACTIVATOR_CLSID: GUID = GUID::from_u128(0xA7D94B2E_6F31_4C8B_9E12_5D4A8C3F210B);
const ZALO_TOAST_ACTIVATOR_CLSID_STR: &str = "{A7D94B2E-6F31-4C8B-9E12-5D4A8C3F210B}";
const ZALO_URI_SCHEME_KEY: PCWSTR = w!("Software\\Classes\\zalo");
const ZALO_URI_DEFAULT_ICON_KEY: PCWSTR = w!("Software\\Classes\\zalo\\DefaultIcon");
const ZALO_URI_COMMAND_KEY: PCWSTR = w!("Software\\Classes\\zalo\\shell\\open\\command");

const MENU_ID_SHOW: usize = 1001;
const MENU_ID_TOGGLE_SOUND: usize = 1002;
const MENU_ID_TOGGLE_AUTOSTART: usize = 1003;
const MENU_ID_QUIT: usize = 1004;

const EMBEDDED_ICO: &[u8] = include_bytes!("../../assets/zalo_rust.ico");

static REPAINT_CTX: OnceLock<Mutex<Option<egui::Context>>> = OnceLock::new();
static TRAY_INSTANCES: OnceLock<Mutex<HashMap<isize, Arc<TrayShared>>>> = OnceLock::new();
static GLOBAL_TRAY: OnceLock<Mutex<Option<TrayController>>> = OnceLock::new();
static ACTIVE_TOASTS: OnceLock<Mutex<VecDeque<ToastNotification>>> = OnceLock::new();
static AUMID_SET: OnceLock<()> = OnceLock::new();
static CF_HTML_FORMAT_ID: OnceLock<u32> = OnceLock::new();
static CF_PNG_FORMAT_ID: OnceLock<u32> = OnceLock::new();
static CF_IMAGE_PNG_FORMAT_ID: OnceLock<u32> = OnceLock::new();
static CF_RTF_FORMAT_ID: OnceLock<u32> = OnceLock::new();
static CF_PREFERRED_DROPEFFECT_ID: OnceLock<u32> = OnceLock::new();
static MAIN_HWND: AtomicIsize = AtomicIsize::new(0);
static MAIN_UI_TID: AtomicU32 = AtomicU32::new(0);
static TASKBAR_CREATED_MSG: AtomicU32 = AtomicU32::new(0);
static TOAST_TAG_SEQ: AtomicU64 = AtomicU64::new(1);
static LAST_TASKBAR_UNREAD: AtomicI32 = AtomicI32::new(0);
type ToastActivationRecord = (String, Option<String>, std::time::Instant);
static LAST_TOAST_ACTIVATION: OnceLock<Mutex<Option<ToastActivationRecord>>> = OnceLock::new();
static DESIRED_SCREENSHOT_HOTKEY: AtomicU64 =
    AtomicU64::new(((MOD_CONTROL.0 | MOD_ALT.0 | MOD_NOREPEAT.0) as u64) << 32 | (b'S' as u64));
static DESIRED_TOGGLE_WINDOW_HOTKEY: AtomicU64 = AtomicU64::new(0);
static LAST_APPLIED_BACKDROP_BY_HWND: OnceLock<Mutex<HashMap<isize, (bool, bool)>>> =
    OnceLock::new();

pub struct SingleInstanceGuard(HANDLE);

impl Drop for SingleInstanceGuard {
    fn drop(&mut self) {
        if !self.0.is_invalid() {
            let _ = unsafe { CloseHandle(self.0) };
        }
    }
}

fn repaint_ctx_slot() -> &'static Mutex<Option<egui::Context>> {
    REPAINT_CTX.get_or_init(|| Mutex::new(None))
}

fn set_repaint_ctx(ctx: &egui::Context) {
    if let Ok(mut guard) = repaint_ctx_slot().lock() {
        *guard = Some(ctx.clone());
    }
}

fn request_ui_repaint() {
    if let Ok(guard) = repaint_ctx_slot().lock()
        && let Some(ctx) = guard.as_ref()
    {
        ctx.request_repaint();
    }
}

fn tray_instances() -> &'static Mutex<HashMap<isize, Arc<TrayShared>>> {
    TRAY_INSTANCES.get_or_init(|| Mutex::new(HashMap::new()))
}

fn global_tray_slot() -> &'static Mutex<Option<TrayController>> {
    GLOBAL_TRAY.get_or_init(|| Mutex::new(None))
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct NotificationEntry {
    title: String,
    body: String,
    thread: Option<(String, u8)>,
}

#[derive(Debug, Default)]
struct TrayInnerState {
    last_unread_count: u32,
    sound_muted: bool,
    auto_start_enabled: bool,
    pending_balloons: VecDeque<NotificationEntry>,
    shown_balloons: VecDeque<Option<(String, u8)>>,
    pending_screenshot_hotkey: bool,
    pending_toggle_window_hotkey: bool,
    last_dblclk_at: Option<std::time::Instant>,
    events: VecDeque<TrayEvent>,
}

impl TrayInnerState {
    fn tooltip_text(&self) -> String {
        format_tray_tooltip(self.last_unread_count)
    }

    fn record_notification(&mut self, title: String, body: String, thread: Option<(&str, u8)>) {
        if self.pending_balloons.len() >= MAX_TRACKED_BALLOONS {
            self.pending_balloons.pop_front();
        }
        self.pending_balloons.push_back(NotificationEntry {
            title,
            body,
            thread: thread.map(|(id, kind)| (id.to_string(), kind)),
        });
    }

    fn take_next_balloon(&mut self) -> Option<(String, String)> {
        let entry = self.pending_balloons.pop_front()?;
        if self.shown_balloons.len() >= MAX_TRACKED_BALLOONS {
            self.shown_balloons.pop_front();
        }
        self.shown_balloons.push_back(entry.thread);
        Some((entry.title, entry.body))
    }

    fn update_status(&mut self, unread_count: u32, sound_muted: bool, auto_start_enabled: bool) {
        self.last_unread_count = unread_count;
        self.sound_muted = sound_muted;
        self.auto_start_enabled = auto_start_enabled;
    }

    /// Processes a shell notification callback event and returns `true` when the main window should be shown.
    fn handle_callback_event(&mut self, event: u32) -> bool {
        self.handle_callback_event_at(event, std::time::Instant::now())
    }

    fn handle_callback_event_at(&mut self, event: u32, now: std::time::Instant) -> bool {
        if event == NIN_BALLOONUSERCLICK {
            let target_thread = self
                .shown_balloons
                .pop_back()
                .or_else(|| self.pending_balloons.pop_back().map(|n| n.thread))
                .flatten();
            if let Some((tid, ttype)) = target_thread {
                self.events.push_back(TrayEvent::FocusThread(tid, ttype));
            } else {
                self.events.push_back(TrayEvent::ShowWindow);
            }
            return true;
        }
        if event == NIN_BALLOONTIMEOUT || event == NIN_BALLOONHIDE {
            let _ = self.shown_balloons.pop_front();
            return false;
        }
        if event == WM_LBUTTONUP {
            if self
                .last_dblclk_at
                .is_some_and(|t| now.saturating_duration_since(t) < Duration::from_millis(600))
            {
                self.last_dblclk_at = None;
                return false;
            }
            self.last_dblclk_at = None;
            if !self.shown_balloons.is_empty() || !self.pending_balloons.is_empty() {
                let target_thread = self
                    .shown_balloons
                    .pop_back()
                    .or_else(|| self.pending_balloons.pop_back().map(|n| n.thread))
                    .flatten();
                self.shown_balloons.clear();
                if let Some((tid, ttype)) = target_thread {
                    self.events.push_back(TrayEvent::FocusThread(tid, ttype));
                    return true;
                }
            }
            self.events.push_back(TrayEvent::ToggleWindow);
            return false;
        }
        if event == WM_LBUTTONDBLCLK {
            self.last_dblclk_at = Some(now);
            self.events.push_back(TrayEvent::ShowWindow);
            return true;
        }
        false
    }
}

struct TrayShared {
    state: Mutex<TrayInnerState>,
    hwnd: AtomicIsize,
    hicon: AtomicIsize,
    badge_hicon: AtomicIsize,
    icon_added: AtomicBool,
    hotkey_registered: AtomicBool,
    toggle_hotkey_registered: AtomicBool,
    session_notification_registered: AtomicBool,
    cleaned_up: AtomicBool,
    notify_lock: Mutex<()>,
}

impl TrayShared {
    fn current_hwnd(&self) -> Option<HWND> {
        let raw = self.hwnd.load(Ordering::Acquire);
        if raw == 0 {
            None
        } else {
            Some(HWND(raw as *mut core::ffi::c_void))
        }
    }

    fn current_hicon(&self) -> HICON {
        let raw = self.hicon.load(Ordering::Acquire);
        if raw != 0 {
            HICON(raw as *mut core::ffi::c_void)
        } else {
            unsafe { LoadIconW(None, IDI_APPLICATION) }.unwrap_or_default()
        }
    }

    /// Returns the active icon (`badge_hicon` when `want_badge`, else base `hicon`) and any
    /// retired dynamic icon to destroy after `Shell_NotifyIconW` applies the new state.
    fn resolve_active_hicon(&self, want_badge: bool) -> (HICON, Option<HICON>) {
        let base_icon = self.current_hicon();
        if want_badge {
            let existing = self.badge_hicon.load(Ordering::Acquire);
            if existing != 0 {
                return (HICON(existing as *mut core::ffi::c_void), None);
            }
            if let Some(created) = create_badged_tray_icon(base_icon) {
                let prev = self.badge_hicon.swap(created.0 as isize, Ordering::AcqRel);
                let retired = (prev != 0).then_some(HICON(prev as *mut core::ffi::c_void));
                return (created, retired);
            }
            return (base_icon, None);
        }

        let prev = self.badge_hicon.swap(0, Ordering::AcqRel);
        let retired = (prev != 0).then_some(HICON(prev as *mut core::ffi::c_void));
        (base_icon, retired)
    }
}

pub struct TrayController {
    shared: Arc<TrayShared>,
    thread_handle: Mutex<Option<JoinHandle<()>>>,
}

impl Default for TrayController {
    fn default() -> Self {
        Self::new()
    }
}

impl TrayController {
    pub fn new() -> Self {
        let shared = Arc::new(TrayShared {
            state: Mutex::new(TrayInnerState::default()),
            hwnd: AtomicIsize::new(0),
            hicon: AtomicIsize::new(0),
            badge_hicon: AtomicIsize::new(0),
            icon_added: AtomicBool::new(false),
            hotkey_registered: AtomicBool::new(false),
            toggle_hotkey_registered: AtomicBool::new(false),
            session_notification_registered: AtomicBool::new(false),
            cleaned_up: AtomicBool::new(false),
            notify_lock: Mutex::new(()),
        });

        let (ready_tx, ready_rx) = mpsc::sync_channel::<()>(1);
        let thread_shared = Arc::clone(&shared);
        let spawned = std::thread::Builder::new()
            .name("zalo-tray".to_string())
            .spawn(move || run_tray_message_loop(thread_shared, ready_tx));

        let handle = match spawned {
            Ok(h) => {
                let _ = ready_rx.recv_timeout(std::time::Duration::from_secs(2));
                Some(h)
            }
            Err(_) => None,
        };

        Self {
            shared,
            thread_handle: Mutex::new(handle),
        }
    }

    pub fn poll_event(&self) -> Option<TrayEvent> {
        self.shared
            .state
            .lock()
            .ok()
            .and_then(|mut s| s.events.pop_front())
    }

    pub fn poll_screenshot_hotkey(&self) -> bool {
        self.shared
            .state
            .lock()
            .map(|mut s| std::mem::take(&mut s.pending_screenshot_hotkey))
            .unwrap_or(false)
    }

    pub fn poll_toggle_window_hotkey(&self) -> bool {
        self.shared
            .state
            .lock()
            .map(|mut s| std::mem::take(&mut s.pending_toggle_window_hotkey))
            .unwrap_or(false)
    }

    pub fn update_status(&self, unread_count: u32, sound_muted: bool, auto_start_enabled: bool) {
        if let Ok(mut state) = self.shared.state.lock() {
            state.update_status(unread_count, sound_muted, auto_start_enabled);
        }
        if let Some(hwnd) = self.shared.current_hwnd() {
            let _ = unsafe { PostMessageW(Some(hwnd), WM_TRAY_SYNC, WPARAM(0), LPARAM(0)) };
        }
    }

    pub fn show_notification(&self, title: &str, body: &str, thread: Option<(&str, u8)>) {
        if let Ok(mut state) = self.shared.state.lock() {
            state.record_notification(title.to_string(), body.to_string(), thread);
        }
        if let Some(hwnd) = self.shared.current_hwnd() {
            let _ = unsafe { PostMessageW(Some(hwnd), WM_TRAY_SYNC, WPARAM(1), LPARAM(0)) };
        }
    }

    pub(super) fn push_show_window(&self) {
        if let Ok(mut state) = self.shared.state.lock() {
            state.events.push_back(TrayEvent::ShowWindow);
        }
    }

    pub fn update_screenshot_hotkey(&self, modifiers: u32, vk: u32) -> bool {
        update_hotkey_on_shared(
            &self.shared,
            &DESIRED_SCREENSHOT_HOTKEY,
            WM_TRAY_UPDATE_HOTKEY,
            modifiers,
            vk,
        )
    }

    pub fn update_toggle_window_hotkey(&self, modifiers: u32, vk: u32) -> bool {
        update_hotkey_on_shared(
            &self.shared,
            &DESIRED_TOGGLE_WINDOW_HOTKEY,
            WM_TRAY_UPDATE_TOGGLE_HOTKEY,
            modifiers,
            vk,
        )
    }

    pub fn cleanup(&self) {
        if self.shared.cleaned_up.swap(true, Ordering::AcqRel) {
            return;
        }

        let raw_hwnd = self.shared.hwnd.swap(0, Ordering::AcqRel);
        if raw_hwnd != 0 {
            if let Ok(mut map) = tray_instances().lock() {
                map.remove(&raw_hwnd);
            }
            let hwnd = HWND(raw_hwnd as *mut core::ffi::c_void);
            if self.shared.hotkey_registered.swap(false, Ordering::AcqRel) {
                let _ = unsafe { UnregisterHotKey(Some(hwnd), HOTKEY_ID_SCREENSHOT) };
            }
            if self.shared.toggle_hotkey_registered.swap(false, Ordering::AcqRel) {
                let _ = unsafe { UnregisterHotKey(Some(hwnd), HOTKEY_ID_TOGGLE_WINDOW) };
            }
            if self
                .shared
                .session_notification_registered
                .swap(false, Ordering::AcqRel)
            {
                unregister_wts_session_notification(hwnd);
            }
            if self.shared.icon_added.swap(false, Ordering::AcqRel) {
                let nid = NOTIFYICONDATAW {
                    cbSize: u32::try_from(std::mem::size_of::<NOTIFYICONDATAW>()).unwrap_or(0),
                    hWnd: hwnd,
                    uID: TRAY_ICON_ID,
                    ..Default::default()
                };
                let _ = unsafe { Shell_NotifyIconW(NIM_DELETE, &nid) };
            }
            let _ = unsafe { PostMessageW(Some(hwnd), WM_CLOSE, WPARAM(0), LPARAM(0)) };
        }

        if let Ok(mut guard) = self.thread_handle.lock()
            && let Some(handle) = guard.take()
            && handle.thread().id() != std::thread::current().id()
        {
            let _ = handle.join();
        }

        let raw_badge = self.shared.badge_hicon.swap(0, Ordering::AcqRel);
        if raw_badge != 0 {
            let _ = unsafe { DestroyIcon(HICON(raw_badge as *mut core::ffi::c_void)) };
        }
        let raw_icon = self.shared.hicon.swap(0, Ordering::AcqRel);
        if raw_icon != 0 {
            let _ = unsafe { DestroyIcon(HICON(raw_icon as *mut core::ffi::c_void)) };
        }
    }
}

impl Drop for TrayController {
    fn drop(&mut self) {
        self.cleanup();
    }
}

fn format_tray_tooltip(unread_count: u32) -> String {
    if unread_count == 0 {
        "Zalo".to_string()
    } else {
        let label = win_tr("tin nhắn chưa đọc", "unread messages");
        format!("Zalo — {unread_count} {label}")
    }
}

fn apply_notify_icon(shared: &TrayShared, nid: &NOTIFYICONDATAW) {
    let already_added = shared.icon_added.load(Ordering::Acquire);
    let op = if already_added { NIM_MODIFY } else { NIM_ADD };
    let mut ok = unsafe { Shell_NotifyIconW(op, nid).as_bool() };
    if !ok && op == NIM_MODIFY {
        ok = unsafe { Shell_NotifyIconW(NIM_ADD, nid).as_bool() };
    }
    shared.icon_added.store(ok, Ordering::Release);
}

fn apply_hotkey_registration(
    hwnd: HWND,
    hotkey_id: i32,
    flag: &AtomicBool,
    mods: u32,
    vk: u32,
) -> bool {
    if flag.swap(false, Ordering::AcqRel) {
        let _ = unsafe { UnregisterHotKey(Some(hwnd), hotkey_id) };
    }
    if vk == 0 {
        return true;
    }
    let registered = unsafe {
        RegisterHotKey(
            Some(hwnd),
            hotkey_id,
            HOT_KEY_MODIFIERS(mods) | MOD_NOREPEAT,
            vk,
        )
    }
    .is_ok();
    flag.store(registered, Ordering::Release);
    registered
}

fn run_tray_message_loop(shared: Arc<TrayShared>, ready_tx: mpsc::SyncSender<()>) {
    let tb_msg = unsafe { RegisterWindowMessageW(w!("TaskbarCreated")) };
    if tb_msg != 0 {
        TASKBAR_CREATED_MSG.store(tb_msg, Ordering::Relaxed);
    }

    let hinstance: windows::Win32::Foundation::HINSTANCE = unsafe { GetModuleHandleW(None) }
        .map(Into::into)
        .unwrap_or_default();
    let class_name = w!("ZaloRustTrayWindowClass");
    let wc = WNDCLASSEXW {
        cbSize: u32::try_from(std::mem::size_of::<WNDCLASSEXW>()).unwrap_or(0),
        lpfnWndProc: Some(tray_wnd_proc),
        hInstance: hinstance,
        lpszClassName: class_name,
        ..Default::default()
    };
    unsafe {
        let _ = RegisterClassExW(&wc);
    }

    let hwnd = match unsafe {
        CreateWindowExW(
            WINDOW_EX_STYLE::default(),
            class_name,
            w!("ZaloRustTray"),
            WS_OVERLAPPED,
            0,
            0,
            0,
            0,
            None,
            None,
            Some(hinstance),
            None,
        )
    } {
        Ok(h) => h,
        Err(_) => {
            let _ = ready_tx.send(());
            return;
        }
    };

    let hicon = load_embedded_tray_icon();
    shared.hwnd.store(hwnd.0 as isize, Ordering::Release);
    shared.hicon.store(hicon.0 as isize, Ordering::Release);
    if let Ok(mut map) = tray_instances().lock() {
        map.insert(hwnd.0 as isize, Arc::clone(&shared));
    }
    if register_wts_session_notification(hwnd) {
        shared
            .session_notification_registered
            .store(true, Ordering::Release);
    }

    let desired = DESIRED_SCREENSHOT_HOTKEY.load(Ordering::Acquire);
    let desired_mods = (desired >> 32) as u32;
    let desired_vk = (desired & 0xFFFF_FFFF) as u32;
    if desired_vk != 0 {
        let _ = apply_hotkey_registration(
            hwnd,
            HOTKEY_ID_SCREENSHOT,
            &shared.hotkey_registered,
            desired_mods,
            desired_vk,
        );
    }

    let desired_toggle = DESIRED_TOGGLE_WINDOW_HOTKEY.load(Ordering::Acquire);
    let toggle_mods = (desired_toggle >> 32) as u32;
    let toggle_vk = (desired_toggle & 0xFFFF_FFFF) as u32;
    if toggle_vk != 0 {
        let _ = apply_hotkey_registration(
            hwnd,
            HOTKEY_ID_TOGGLE_WINDOW,
            &shared.toggle_hotkey_registered,
            toggle_mods,
            toggle_vk,
        );
    }

    let (tip, want_badge) = shared
        .state
        .lock()
        .map(|s| (s.tooltip_text(), s.last_unread_count > 0))
        .unwrap_or_else(|_| ("Zalo".to_string(), false));
    let (active_hicon, retired) = shared.resolve_active_hicon(want_badge);
    let mut nid = NOTIFYICONDATAW {
        cbSize: u32::try_from(std::mem::size_of::<NOTIFYICONDATAW>()).unwrap_or(0),
        hWnd: hwnd,
        uID: TRAY_ICON_ID,
        uFlags: NIF_ICON | NIF_TIP | NIF_MESSAGE,
        uCallbackMessage: WM_TRAY_ICON,
        hIcon: active_hicon,
        ..Default::default()
    };
    copy_wide_trunc(&mut nid.szTip, &tip);

    apply_notify_icon(&shared, &nid);
    if let Some(old) = retired {
        let _ = unsafe { DestroyIcon(old) };
    }
    let _ = ready_tx.send(());

    let mut msg = MSG::default();
    while unsafe { GetMessageW(&mut msg, None, 0, 0) }.as_bool() {
        unsafe {
            let _ = TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
    }
}

fn sync_tray_icon(shared: &TrayShared, with_balloon: bool) {
    let _guard = match shared.notify_lock.lock() {
        Ok(g) => g,
        Err(_) => return,
    };
    let Some(hwnd) = shared.current_hwnd() else {
        return;
    };

    let (tip, unread_count, balloon) = match shared.state.lock() {
        Ok(mut state) => {
            let tip = state.tooltip_text();
            let unread = state.last_unread_count;
            let balloon = if with_balloon {
                state.take_next_balloon()
            } else {
                None
            };
            (tip, unread, balloon)
        }
        Err(_) => return,
    };

    let (hicon, retired_badge) = shared.resolve_active_hicon(unread_count > 0);

    if let Some((title, body)) = balloon {
        if let Some(main_hwnd) = find_own_main_hwnd_with_tray(Some(hwnd)) {
            flash_hwnd_if_background(main_hwnd);
        }

        let mut nid = NOTIFYICONDATAW {
            cbSize: u32::try_from(std::mem::size_of::<NOTIFYICONDATAW>()).unwrap_or(0),
            hWnd: hwnd,
            uID: TRAY_ICON_ID,
            uFlags: NIF_ICON | NIF_TIP | NIF_INFO | NIF_MESSAGE,
            uCallbackMessage: WM_TRAY_ICON,
            hIcon: hicon,
            dwInfoFlags: NIIF_INFO | NIIF_NOSOUND,
            ..Default::default()
        };
        copy_wide_trunc(&mut nid.szTip, &tip);
        copy_wide_trunc(&mut nid.szInfoTitle, &title);
        copy_wide_trunc(&mut nid.szInfo, &body);
        apply_notify_icon(shared, &nid);
    } else {
        let mut tip_nid = NOTIFYICONDATAW {
            cbSize: u32::try_from(std::mem::size_of::<NOTIFYICONDATAW>()).unwrap_or(0),
            hWnd: hwnd,
            uID: TRAY_ICON_ID,
            uFlags: NIF_ICON | NIF_TIP | NIF_MESSAGE,
            uCallbackMessage: WM_TRAY_ICON,
            hIcon: hicon,
            ..Default::default()
        };
        copy_wide_trunc(&mut tip_nid.szTip, &tip);
        apply_notify_icon(shared, &tip_nid);
    }

    if let Some(old) = retired_badge {
        let _ = unsafe { DestroyIcon(old) };
    }
}

fn active_toasts_slot() -> &'static Mutex<VecDeque<ToastNotification>> {
    ACTIVE_TOASTS.get_or_init(|| Mutex::new(VecDeque::new()))
}

fn ensure_aumid_initialized() {
    let _ = AUMID_SET.get_or_init(|| {
        let _ = unsafe { SetCurrentProcessExplicitAppUserModelID(w!("ZaloRust.Desktop")) };
    });
}

pub fn init_tray_icon() {
    ensure_aumid_initialized();
    let Ok(mut slot) = global_tray_slot().lock() else {
        return;
    };
    if slot.is_none() {
        *slot = Some(TrayController::new());
    }
}

pub(super) fn trigger_show_main_window() {
    if let Ok(slot) = global_tray_slot().lock()
        && let Some(ctrl) = slot.as_ref()
    {
        ctrl.push_show_window();
    }
    request_ui_repaint();
    set_main_window_visible(true);
}

pub fn cleanup_tray_icon() {
    super::notify_popup_win::shutdown();
    shutdown_toast_com_activator();
    if let Ok(mut toasts) = active_toasts_slot().lock() {
        toasts.clear();
    }
    let controller = global_tray_slot()
        .lock()
        .ok()
        .and_then(|mut slot| slot.take());
    if let Some(c) = controller {
        c.cleanup();
    }
}

pub fn poll_tray_event() -> Option<TrayEvent> {
    let guard = global_tray_slot().lock().ok()?;
    guard.as_ref()?.poll_event()
}

pub fn poll_screenshot_hotkey() -> bool {
    let Ok(guard) = global_tray_slot().lock() else {
        return false;
    };
    guard
        .as_ref()
        .is_some_and(TrayController::poll_screenshot_hotkey)
}

pub fn poll_toggle_window_hotkey() -> bool {
    let Ok(guard) = global_tray_slot().lock() else {
        return false;
    };
    guard
        .as_ref()
        .is_some_and(TrayController::poll_toggle_window_hotkey)
}

pub fn take_toggle_window_hotkey_pressed() -> bool {
    poll_toggle_window_hotkey()
}

pub fn is_windows_high_contrast() -> bool {
    let cb_size = u32::try_from(std::mem::size_of::<HIGHCONTRASTW>()).unwrap_or(0);
    let mut hc = HIGHCONTRASTW {
        cbSize: cb_size,
        ..Default::default()
    };
    let ok = unsafe {
        SystemParametersInfoW(
            SPI_GETHIGHCONTRAST,
            cb_size,
            Some((&mut hc as *mut HIGHCONTRASTW).cast()),
            SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS(0),
        )
    }
    .is_ok();
    ok && hc.dwFlags.contains(HCF_HIGHCONTRASTON)
}

pub fn is_os_animations_enabled() -> bool {
    let mut enabled = TRUE;
    let ok = unsafe {
        SystemParametersInfoW(
            SPI_GETCLIENTAREAANIMATION,
            0,
            Some((&mut enabled as *mut BOOL).cast()),
            SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS(0),
        )
    }
    .is_ok();
    if ok { enabled.as_bool() } else { true }
}

struct RegKeyGuard(HKEY);

impl Drop for RegKeyGuard {
    fn drop(&mut self) {
        if !self.0.is_invalid() {
            let _ = unsafe { RegCloseKey(self.0) };
        }
    }
}

fn reg_sz_is_expand(val_type: REG_VALUE_TYPE) -> Option<bool> {
    match val_type {
        REG_SZ => Some(false),
        REG_EXPAND_SZ => Some(true),
        _ => None,
    }
}

fn reg_open_hkcu_read(subkey: PCWSTR) -> Option<RegKeyGuard> {
    let mut hkey = HKEY::default();
    let res = unsafe { RegOpenKeyExW(HKEY_CURRENT_USER, subkey, Some(0), KEY_READ, &mut hkey) };
    (res == ERROR_SUCCESS).then_some(RegKeyGuard(hkey))
}

fn reg_read_sz_with_type(hkey: HKEY, value_name: PCWSTR) -> Option<(String, bool)> {
    let mut val_type = REG_VALUE_TYPE::default();
    let mut cb_data = 0u32;
    let query_len = unsafe {
        RegQueryValueExW(
            hkey,
            value_name,
            None,
            Some(&mut val_type),
            None,
            Some(&mut cb_data),
        )
    };
    if query_len != ERROR_SUCCESS {
        return None;
    }
    let is_expand = reg_sz_is_expand(val_type)?;
    if cb_data == 0 {
        return Some((String::new(), is_expand));
    }

    let mut buf = vec![0u8; cb_data as usize];
    let query_val = unsafe {
        RegQueryValueExW(
            hkey,
            value_name,
            None,
            Some(&mut val_type),
            Some(buf.as_mut_ptr()),
            Some(&mut cb_data),
        )
    };
    if query_val != ERROR_SUCCESS {
        return None;
    }
    let is_expand = reg_sz_is_expand(val_type)?;

    let wide_len = (cb_data as usize / 2).min(buf.len() / 2);
    let words: Vec<u16> = buf[..wide_len * 2]
        .as_chunks::<2>()
        .0
        .iter()
        .map(|c| u16::from_le_bytes(*c))
        .take_while(|&ch| ch != 0)
        .collect();
    Some((String::from_utf16_lossy(&words), is_expand))
}

fn reg_read_sz(hkey: HKEY, value_name: PCWSTR) -> Option<String> {
    reg_read_sz_with_type(hkey, value_name).map(|(s, _)| s)
}

fn reg_write_sz_typed(
    subkey: PCWSTR,
    value_name: PCWSTR,
    value: &str,
    expand_sz: bool,
) -> Result<()> {
    let wide = to_wide_null(value);
    let bytes = unsafe {
        std::slice::from_raw_parts(
            wide.as_ptr().cast::<u8>(),
            wide.len() * std::mem::size_of::<u16>(),
        )
    };
    let mut hkey = HKEY::default();
    let open_res = unsafe {
        RegCreateKeyExW(
            HKEY_CURRENT_USER,
            subkey,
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
        return Err(anyhow!(
            "Không mở được khóa Registry (mã lỗi {})",
            open_res.0
        ));
    }
    let _guard = RegKeyGuard(hkey);

    let reg_type = if expand_sz { REG_EXPAND_SZ } else { REG_SZ };
    let set_res = unsafe { RegSetValueExW(hkey, value_name, Some(0), reg_type, Some(bytes)) };
    if set_res != ERROR_SUCCESS {
        return Err(anyhow!(
            "Không ghi được giá trị Registry (mã lỗi {})",
            set_res.0
        ));
    }
    Ok(())
}

fn reg_write_sz(subkey: PCWSTR, value_name: PCWSTR, value: &str) -> Result<()> {
    reg_write_sz_typed(subkey, value_name, value, false)
}

fn reg_delete_value(subkey: PCWSTR, value_name: PCWSTR) -> Result<()> {
    let mut hkey = HKEY::default();
    let open_res = unsafe {
        RegOpenKeyExW(
            HKEY_CURRENT_USER,
            subkey,
            Some(0),
            KEY_SET_VALUE,
            &mut hkey,
        )
    };
    if open_res == ERROR_FILE_NOT_FOUND {
        return Ok(());
    }
    if open_res != ERROR_SUCCESS {
        return Err(anyhow!(
            "Không mở được khóa Registry (mã lỗi {})",
            open_res.0
        ));
    }
    let _guard = RegKeyGuard(hkey);

    let del_res = unsafe { RegDeleteValueW(hkey, value_name) };
    if del_res != ERROR_SUCCESS && del_res != ERROR_FILE_NOT_FOUND {
        return Err(anyhow!(
            "Không xóa được giá trị Registry (mã lỗi {})",
            del_res.0
        ));
    }
    Ok(())
}

fn reg_delete_tree_hkcu(subkey: PCWSTR, err_context: &str) -> Result<()> {
    let res = unsafe { RegDeleteTreeW(HKEY_CURRENT_USER, subkey) };
    if res != ERROR_SUCCESS && res != ERROR_FILE_NOT_FOUND {
        return Err(anyhow!("{err_context} (mã lỗi {})", res.0));
    }
    Ok(())
}

fn notify_shell_assoc_changed() {
    unsafe {
        SHChangeNotify(SHCNE_ASSOCCHANGED, SHCNF_IDLIST, None, None);
    }
}

#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
struct ZaloUriBackup {
    root_default: Option<String>,
    root_default_expand: bool,
    url_protocol: Option<String>,
    default_icon: Option<String>,
    default_icon_expand: bool,
    command: String,
    command_expand: bool,
}

fn zalo_uri_backup_path() -> Option<PathBuf> {
    zalo_store::paths::app_data_dir()
        .ok()
        .map(|d| d.join("zalo_uri_backup.json"))
}

fn current_exe_clean_path() -> Result<String> {
    let exe_path = std::env::current_exe().context("Không xác định được đường dẫn ứng dụng")?;
    let raw = exe_path.to_string_lossy();
    let clean = raw.strip_prefix(r"\\?\").unwrap_or(&raw).trim().to_string();
    if clean.is_empty() {
        return Err(anyhow!("Đường dẫn ứng dụng trống"));
    }
    Ok(clean)
}

fn format_zalo_uri_command(exe_clean: &str) -> String {
    format!("\"{exe_clean}\" \"--\" \"%1\"")
}

fn format_zalo_uri_default_icon(exe_clean: &str) -> String {
    format!("\"{exe_clean}\",0")
}

fn extract_exe_from_uri_command(cmd: &str) -> Option<String> {
    let trimmed = cmd.trim();
    if trimmed.is_empty() {
        return None;
    }
    if let Some(rest) = trimmed.strip_prefix('"') {
        let end = rest.find('"')?;
        let exe = rest[..end].trim();
        return (!exe.is_empty()).then(|| exe.to_string());
    }
    let lower = trimmed.to_ascii_lowercase();
    let mut search_from = 0;
    while let Some(rel_idx) = lower[search_from..].find(".exe") {
        let end = search_from + rel_idx + 4;
        let at_token_boundary = trimmed[end..]
            .chars()
            .next()
            .is_none_or(char::is_whitespace);
        if at_token_boundary {
            let exe = trimmed[..end].trim();
            if !exe.is_empty() {
                return Some(exe.to_string());
            }
        }
        search_from = end;
    }
    trimmed
        .split_whitespace()
        .next()
        .filter(|s| !s.is_empty())
        .map(str::to_string)
}

fn is_zalo_rust_uri_command(cmd: &str) -> bool {
    let Some(exe) = extract_exe_from_uri_command(cmd) else {
        return false;
    };
    Path::new(&exe)
        .file_name()
        .and_then(|name| name.to_str())
        .is_some_and(|name| name.eq_ignore_ascii_case("zalorust.exe"))
}

fn is_zalo_uri_command_for_exe(cmd: &str, exe_clean: &str) -> bool {
    let trimmed = cmd.trim();
    let exe_trimmed = exe_clean.trim();
    if trimmed.is_empty() || exe_trimmed.is_empty() {
        return false;
    }
    let expected_new = format_zalo_uri_command(exe_trimmed);
    let expected_legacy = format!("\"{exe_trimmed}\" \"%1\"");
    trimmed.eq_ignore_ascii_case(&expected_new) || trimmed.eq_ignore_ascii_case(&expected_legacy)
}

fn read_current_zalo_uri_snapshot() -> Option<ZaloUriBackup> {
    let root_key = reg_open_hkcu_read(ZALO_URI_SCHEME_KEY)?;
    let (root_default, root_default_expand) =
        match reg_read_sz_with_type(root_key.0, PCWSTR::null()) {
            Some((val, expand)) => (Some(val), expand),
            None => (None, false),
        };
    let url_protocol = reg_read_sz(root_key.0, w!("URL Protocol"));

    let (default_icon, default_icon_expand) = match reg_open_hkcu_read(ZALO_URI_DEFAULT_ICON_KEY)
        .and_then(|icon_key| reg_read_sz_with_type(icon_key.0, PCWSTR::null()))
    {
        Some((val, expand)) => (Some(val), expand),
        None => (None, false),
    };

    let cmd_key = reg_open_hkcu_read(ZALO_URI_COMMAND_KEY)?;
    let (command, command_expand) = reg_read_sz_with_type(cmd_key.0, PCWSTR::null())?;
    if command.trim().is_empty() {
        return None;
    }

    Some(ZaloUriBackup {
        root_default,
        root_default_expand,
        url_protocol,
        default_icon,
        default_icon_expand,
        command,
        command_expand,
    })
}

fn read_current_zalo_uri_command() -> Option<String> {
    let cmd_key = reg_open_hkcu_read(ZALO_URI_COMMAND_KEY)?;
    reg_read_sz(cmd_key.0, PCWSTR::null())
}

fn load_valid_zalo_uri_backup(path: &Path) -> Option<ZaloUriBackup> {
    let raw = std::fs::read_to_string(path).ok()?;
    let backup: ZaloUriBackup = serde_json::from_str(&raw).ok()?;
    if is_zalo_rust_uri_command(&backup.command) {
        return None;
    }
    let exe = extract_exe_from_uri_command(&backup.command)?;
    Path::new(&exe).is_file().then_some(backup)
}

fn restore_zalo_uri_backup(backup: &ZaloUriBackup) -> Result<()> {
    match backup.root_default.as_deref() {
        Some(val) => {
            reg_write_sz_typed(
                ZALO_URI_SCHEME_KEY,
                PCWSTR::null(),
                val,
                backup.root_default_expand,
            )?;
        }
        None => {
            reg_delete_value(ZALO_URI_SCHEME_KEY, PCWSTR::null())?;
        }
    }
    reg_write_sz(
        ZALO_URI_SCHEME_KEY,
        w!("URL Protocol"),
        backup.url_protocol.as_deref().unwrap_or(""),
    )?;
    match backup.default_icon.as_deref() {
        Some(icon) => {
            reg_write_sz_typed(
                ZALO_URI_DEFAULT_ICON_KEY,
                PCWSTR::null(),
                icon,
                backup.default_icon_expand,
            )?;
        }
        None => {
            reg_delete_tree_hkcu(
                ZALO_URI_DEFAULT_ICON_KEY,
                "Không xóa được DefaultIcon của giao thức zalo://",
            )?;
        }
    }
    reg_write_sz_typed(
        ZALO_URI_COMMAND_KEY,
        PCWSTR::null(),
        &backup.command,
        backup.command_expand,
    )?;
    Ok(())
}

pub fn is_zalo_uri_protocol_registered() -> bool {
    let Some(root_key) = reg_open_hkcu_read(ZALO_URI_SCHEME_KEY) else {
        return false;
    };
    if reg_read_sz(root_key.0, w!("URL Protocol")).is_none() {
        return false;
    }
    let Some(cmd_key) = reg_open_hkcu_read(ZALO_URI_COMMAND_KEY) else {
        return false;
    };
    let Some(cmd) = reg_read_sz(cmd_key.0, PCWSTR::null()) else {
        return false;
    };
    let Ok(exe_clean) = current_exe_clean_path() else {
        return false;
    };
    is_zalo_uri_command_for_exe(&cmd, &exe_clean)
}

pub fn set_zalo_uri_protocol_registered(enabled: bool) -> Result<()> {
    if enabled {
        let exe_clean = current_exe_clean_path()?;
        if let Some(snap) = read_current_zalo_uri_snapshot()
            && !is_zalo_uri_command_for_exe(&snap.command, &exe_clean)
            && !is_zalo_rust_uri_command(&snap.command)
            && let Some(backup_path) = zalo_uri_backup_path()
        {
            match serde_json::to_string_pretty(&snap) {
                Ok(json) => {
                    if let Err(err) = std::fs::write(&backup_path, json) {
                        tracing::warn!(
                            "Không thể lưu sao lưu giao thức zalo:// tại {}: {err}",
                            backup_path.display()
                        );
                    }
                }
                Err(err) => {
                    tracing::warn!("Không thể tuần tự hóa sao lưu giao thức zalo://: {err}");
                }
            }
        }

        let command = format_zalo_uri_command(&exe_clean);
        let icon_val = format_zalo_uri_default_icon(&exe_clean);
        reg_write_sz(ZALO_URI_SCHEME_KEY, PCWSTR::null(), "URL:Zalo Protocol")?;
        reg_write_sz(ZALO_URI_SCHEME_KEY, w!("URL Protocol"), "")?;
        reg_write_sz(ZALO_URI_DEFAULT_ICON_KEY, PCWSTR::null(), &icon_val)?;
        reg_write_sz(ZALO_URI_COMMAND_KEY, PCWSTR::null(), &command)?;
        notify_shell_assoc_changed();
        Ok(())
    } else {
        let current_cmd = read_current_zalo_uri_command();
        if !is_zalo_uri_protocol_registered()
            && !current_cmd.as_deref().is_some_and(is_zalo_rust_uri_command)
        {
            return Ok(());
        }

        let backup_path = zalo_uri_backup_path();
        if let Some(backup) = backup_path.as_deref().and_then(load_valid_zalo_uri_backup) {
            restore_zalo_uri_backup(&backup)?;
        } else {
            reg_delete_tree_hkcu(
                ZALO_URI_SCHEME_KEY,
                "Không xóa được đăng ký giao thức zalo://",
            )?;
        }
        if let Some(path) = backup_path {
            let _ = std::fs::remove_file(path);
        }
        notify_shell_assoc_changed();
        Ok(())
    }
}

/// Reads `HKCU\Software\Microsoft\Windows\CurrentVersion\Themes\Personalize\AppsUseLightTheme`.
/// Returns `true` when Windows is configured for Dark mode (`0`), otherwise `false`.
pub fn is_system_dark_mode() -> bool {
    let mut hkey = HKEY::default();
    let status = unsafe {
        RegOpenKeyExW(
            HKEY_CURRENT_USER,
            w!("Software\\Microsoft\\Windows\\CurrentVersion\\Themes\\Personalize"),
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
    let mut buf = [0u8; 4];
    let mut cb_data = u32::try_from(buf.len()).unwrap_or(4);
    let query = unsafe {
        RegQueryValueExW(
            hkey,
            w!("AppsUseLightTheme"),
            None,
            Some(&mut val_type),
            Some(buf.as_mut_ptr()),
            Some(&mut cb_data),
        )
    };
    if query != ERROR_SUCCESS || val_type != REG_DWORD || cb_data != 4 {
        return false;
    }
    u32::from_le_bytes(buf) == 0
}

pub fn update_tray_status(unread_count: u32, sound_muted: bool, auto_start_enabled: bool) {
    if let Ok(guard) = global_tray_slot().lock()
        && let Some(controller) = guard.as_ref()
    {
        controller.update_status(unread_count, sound_muted, auto_start_enabled);
    }
}

pub fn notify_incoming_message(title: &str, body: &str) {
    notify_incoming_message_for_thread(title, body, None);
}

pub fn notify_incoming_message_for_thread(title: &str, body: &str, thread: Option<(&str, u8)>) {
    notify_incoming_message_for_thread_with_media(title, body, thread, None, None);
}

pub fn notify_incoming_message_for_thread_with_media(
    title: &str,
    body: &str,
    thread: Option<(&str, u8)>,
    avatar_path: Option<&Path>,
    hero_image_path: Option<&Path>,
) {
    notify_incoming_message_for_thread_with_options(
        title,
        body,
        thread,
        avatar_path,
        hero_image_path,
        true,
    );
}

pub fn notify_incoming_message_for_thread_with_options(
    title: &str,
    body: &str,
    thread: Option<(&str, u8)>,
    avatar_path: Option<&Path>,
    hero_image_path: Option<&Path>,
    allow_quick_reply: bool,
) {
    let popup_payload = super::notify_popup_win::PopupNotificationPayload {
        title: title.to_string(),
        body: body.to_string(),
        avatar_path: avatar_path.map(Path::to_path_buf),
        group: thread.map(|(tid, ttype)| thread_toast_group(i32::from(ttype), tid)),
        click_action: match thread {
            Some((tid, ttype)) => super::notify_popup_win::PopupClickAction::FocusThread {
                thread_id: tid.to_string(),
                thread_type: i32::from(ttype),
            },
            None => super::notify_popup_win::PopupClickAction::ShowWindow,
        },
    };
    if super::notify_popup_win::show(popup_payload) {
        flash_taskbar_window();
        return;
    }

    let shown = match thread {
        Some((tid, ttype)) => dispatch_winrt_toast_for_thread_only(
            title,
            body,
            avatar_path,
            hero_image_path,
            Some(tid),
            i32::from(ttype),
            allow_quick_reply,
        ),
        None => dispatch_winrt_toast_for_thread_only(
            title,
            body,
            avatar_path,
            hero_image_path,
            None,
            0,
            false,
        ),
    };
    if shown {
        flash_taskbar_window();
        return;
    }
    let Ok(mut slot) = global_tray_slot().lock() else {
        return;
    };
    let controller = slot.get_or_insert_with(TrayController::new);
    controller.show_notification(title, body, thread);
}

pub fn notify_friend_request_toast(title: &str, body: &str, avatar_path: Option<&Path>) -> bool {
    let popup_payload = super::notify_popup_win::PopupNotificationPayload {
        title: title.to_string(),
        body: body.to_string(),
        avatar_path: avatar_path.map(Path::to_path_buf),
        group: Some("friend_requests".to_string()),
        click_action: super::notify_popup_win::PopupClickAction::OpenFriendRequests,
    };
    if super::notify_popup_win::show(popup_payload) {
        flash_taskbar_window();
        return true;
    }

    let action_label = sanitize_and_escape_xml(win_tr("Xem lời mời", "View Request"));
    let actions_xml = format!(
        r#"<actions><action content="{action_label}" arguments="action=open_friend_requests" activationType="foreground"/></actions>"#
    );
    let xml = build_winrt_toast_xml_with_launch(
        title,
        body,
        avatar_path,
        None,
        Some("action=open_friend_requests"),
        &actions_xml,
    );
    let tag = sanitize_toast_id(&format!("fr_{}", TOAST_TAG_SEQ.fetch_add(1, Ordering::Relaxed)));
    if dispatch_winrt_toast_xml(&xml, Some("friend_requests"), Some(&tag)) {
        flash_taskbar_window();
        return true;
    }
    if let Ok(mut slot) = global_tray_slot().lock() {
        let controller = slot.get_or_insert_with(TrayController::new);
        controller.show_notification(title, body, None);
    }
    false
}

fn update_hotkey_on_shared(
    shared: &TrayShared,
    desired_slot: &AtomicU64,
    msg: u32,
    modifiers: u32,
    vk: u32,
) -> bool {
    let clean_mods = modifiers | MOD_NOREPEAT.0;
    let packed = (u64::from(clean_mods) << 32) | u64::from(vk);
    desired_slot.store(packed, Ordering::Release);
    let Some(hwnd) = shared.current_hwnd() else {
        return vk == 0;
    };
    let mut result = 0usize;
    let sent = unsafe {
        SendMessageTimeoutW(
            hwnd,
            msg,
            WPARAM(clean_mods as usize),
            LPARAM(vk as isize),
            SMTO_ABORTIFHUNG,
            1000,
            Some(&mut result),
        )
    };
    sent.0 != 0 && result != 0
}

fn update_global_hotkey_impl(
    desired_slot: &AtomicU64,
    msg: u32,
    modifiers: u32,
    vk: u32,
) -> bool {
    let shared_opt = global_tray_slot()
        .lock()
        .ok()
        .and_then(|slot| slot.as_ref().map(|c| Arc::clone(&c.shared)));
    if let Some(shared) = shared_opt {
        update_hotkey_on_shared(&shared, desired_slot, msg, modifiers, vk)
    } else {
        let clean_mods = modifiers | MOD_NOREPEAT.0;
        let packed = (u64::from(clean_mods) << 32) | u64::from(vk);
        desired_slot.store(packed, Ordering::Release);
        vk == 0
    }
}

/// Updates the global screenshot hotkey registered on the tray window's thread (`vk = 0` disables).
pub fn update_global_screenshot_hotkey(modifiers: u32, vk: u32) -> bool {
    update_global_hotkey_impl(
        &DESIRED_SCREENSHOT_HOTKEY,
        WM_TRAY_UPDATE_HOTKEY,
        modifiers,
        vk,
    )
}

/// Updates the global toggle-window hotkey registered on the tray window's thread (`vk = 0` disables).
pub fn update_global_toggle_window_hotkey(modifiers: u32, vk: u32) -> bool {
    update_global_hotkey_impl(
        &DESIRED_TOGGLE_WINDOW_HOTKEY,
        WM_TRAY_UPDATE_TOGGLE_HOTKEY,
        modifiers,
        vk,
    )
}

fn sanitize_and_escape_xml(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len() + 16);
    for ch in raw.chars() {
        if ch.is_control() && !matches!(ch, '\t' | '\n' | '\r') {
            continue;
        }
        match ch {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&apos;"),
            _ => out.push(ch),
        }
    }
    out
}

fn ensure_toast_image_with_extension(path: &Path) -> Option<PathBuf> {
    if !path.is_file() {
        return None;
    }
    if path.extension().is_some() {
        return Some(path.to_path_buf());
    }
    let mut file = std::fs::File::open(path).ok()?;
    let mut buf = [0u8; 64];
    let mut n = 0usize;
    while n < buf.len() {
        match file.read(&mut buf[n..]) {
            Ok(0) => break,
            Ok(read) => n += read,
            Err(_) => return None,
        }
    }
    let ext = match image::guess_format(&buf[..n]).ok()? {
        ImageFormat::Png => "png",
        ImageFormat::Jpeg => "jpg",
        ImageFormat::Gif => "gif",
        ImageFormat::WebP => "webp",
        ImageFormat::Bmp => "bmp",
        ImageFormat::Ico => "ico",
        _ => return None,
    };
    let stem = path.file_stem()?.to_string_lossy();
    let dir = std::env::temp_dir().join("ZaloRust-toast-img");
    let dst = dir.join(format!("{stem}.{ext}"));
    if !dst.is_file() {
        std::fs::create_dir_all(&dir).ok()?;
        std::fs::copy(path, &dst).ok()?;
    }
    Some(dst)
}

fn path_to_file_uri(path: &Path) -> Option<String> {
    if !path.is_file() {
        return None;
    }
    let abs = if path.is_relative() {
        std::path::absolute(path).ok()?
    } else {
        path.to_path_buf()
    };
    let raw_str = abs.to_string_lossy();
    let clean = raw_str.strip_prefix(r"\\?\").unwrap_or(&raw_str);
    let slashed = clean.replace('\\', "/");
    let mut encoded = String::from("file:///");
    for b in slashed.as_bytes() {
        match *b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' | b'/' | b':' => {
                encoded.push(char::from(*b));
            }
            byte => {
                encoded.push('%');
                let hi = (byte >> 4) & 0xF;
                let lo = byte & 0xF;
                encoded.push(char::from(if hi < 10 { b'0' + hi } else { b'A' + (hi - 10) }));
                encoded.push(char::from(if lo < 10 { b'0' + lo } else { b'A' + (lo - 10) }));
            }
        }
    }
    Some(encoded)
}

#[cfg(test)]
fn build_winrt_toast_xml(
    title: &str,
    body: &str,
    avatar_path: Option<&Path>,
    image_path: Option<&Path>,
) -> String {
    build_winrt_toast_xml_for_thread(title, body, avatar_path, image_path, None, 0, false)
}

fn sanitize_toast_id(raw: &str) -> String {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return "default".to_string();
    }
    let mut out = String::with_capacity(trimmed.len().min(64));
    for ch in trimmed.chars() {
        if out.len() >= 64 {
            break;
        }
        if ch.is_ascii_alphanumeric() || ch == '_' || ch == '-' {
            out.push(ch);
        } else {
            out.push('_');
        }
    }
    let clean = out.trim_matches('_');
    if clean.is_empty() {
        let mut hash: u64 = 0xcbf29ce484222325;
        for b in trimmed.as_bytes() {
            hash ^= u64::from(*b);
            hash = hash.wrapping_mul(0x100000001b3);
        }
        format!("id_{hash:016x}")
    } else {
        clean.to_string()
    }
}

pub fn thread_toast_group(thread_type: i32, thread_id: &str) -> String {
    sanitize_toast_id(&format!("t{thread_type}_{}", thread_id.trim()))
}

pub fn clear_toast_notifications_for_group(group: &str) {
    let trimmed = group.trim();
    if trimmed.is_empty() {
        return;
    }
    let clean_group = sanitize_toast_id(trimmed);
    super::notify_popup_win::dismiss_if_group(&clean_group);
    let _com_guard = ToastComGuard::init();
    ensure_aumid_initialized();
    if let Ok(history) = ToastNotificationManager::History() {
        let _ = history.RemoveGroupWithId(
            &HSTRING::from(clean_group),
            &HSTRING::from(ZALO_TOAST_AUMID),
        );
    }
}

pub fn clear_all_toast_notifications() {
    super::notify_popup_win::dismiss_all();
    if let Ok(mut toasts) = active_toasts_slot().lock() {
        toasts.clear();
    }
    let _com_guard = ToastComGuard::init();
    ensure_aumid_initialized();
    if let Ok(history) = ToastNotificationManager::History() {
        let _ = history.ClearWithId(&HSTRING::from(ZALO_TOAST_AUMID));
    }
}

fn build_winrt_toast_xml_with_launch(
    title: &str,
    body: &str,
    avatar_path: Option<&Path>,
    image_path: Option<&Path>,
    launch_arg: Option<&str>,
    actions_xml: &str,
) -> String {
    let esc_title = sanitize_and_escape_xml(title);
    let esc_body = sanitize_and_escape_xml(body);
    let avatar_xml = avatar_path
        .and_then(ensure_toast_image_with_extension)
        .and_then(|p| path_to_file_uri(&p))
        .map(|uri| {
            let esc = sanitize_and_escape_xml(&uri);
            format!(r#"<image placement="appLogoOverride" hint-crop="circle" src="{esc}"/>"#)
        })
        .unwrap_or_default();
    let hero_xml = image_path
        .and_then(ensure_toast_image_with_extension)
        .and_then(|p| path_to_file_uri(&p))
        .map(|uri| {
            let esc = sanitize_and_escape_xml(&uri);
            format!(r#"<image placement="hero" src="{esc}"/>"#)
        })
        .unwrap_or_default();
    let launch_attr = launch_arg
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(|arg| {
            let esc = sanitize_and_escape_xml(arg);
            format!(r#" launch="{esc}""#)
        })
        .unwrap_or_default();

    format!(
        r#"<toast{launch_attr}><visual><binding template="ToastGeneric"><text>{esc_title}</text><text>{esc_body}</text>{avatar_xml}{hero_xml}</binding></visual>{actions_xml}<audio silent="true"/></toast>"#
    )
}

fn build_quick_reply_actions_xml(thread_type: i32, thread_id: &str, background: bool) -> String {
    let esc_tid = sanitize_and_escape_xml(thread_id);
    let activation_type = if background {
        "background"
    } else {
        "foreground"
    };
    let placeholder = sanitize_and_escape_xml(win_tr("Trả lời nhanh...", "Quick reply..."));
    let send = sanitize_and_escape_xml(win_tr("Gửi", "Send"));
    let mark_read = sanitize_and_escape_xml(win_tr("Đánh dấu đã đọc", "Mark as read"));
    format!(
        r#"<actions><input id="reply" type="text" placeHolderContent="{placeholder}"/><action content="{send}" arguments="reply={thread_type}:{esc_tid}" activationType="{activation_type}" hint-inputId="reply"/><action content="{mark_read}" arguments="mark_read={thread_type}:{esc_tid}" activationType="{activation_type}"/></actions>"#
    )
}

fn build_winrt_toast_xml_for_thread(
    title: &str,
    body: &str,
    avatar_path: Option<&Path>,
    image_path: Option<&Path>,
    thread_id: Option<&str>,
    thread_type: i32,
    allow_quick_reply: bool,
) -> String {
    let clean_tid = thread_id.map(str::trim).filter(|s| !s.is_empty());
    let launch_arg = clean_tid.map(|tid| format!("thread={thread_type}:{tid}"));
    let actions_xml = match clean_tid {
        Some(tid) if allow_quick_reply => {
            build_quick_reply_actions_xml(thread_type, tid, is_toast_com_activator_registered())
        }
        _ => String::new(),
    };

    build_winrt_toast_xml_with_launch(
        title,
        body,
        avatar_path,
        image_path,
        launch_arg.as_deref(),
        &actions_xml,
    )
}

struct ToastActivatorComState {
    cookie: u32,
    registered_com: bool,
}

static TOAST_ACTIVATOR_STATE: OnceLock<Mutex<ToastActivatorComState>> = OnceLock::new();
static TOAST_ACTIVATOR_READY: AtomicBool = AtomicBool::new(false);
static POWER_RESUMED_FLAG: AtomicBool = AtomicBool::new(false);
static OS_SESSION_LOCKED_PENDING: AtomicBool = AtomicBool::new(false);
static UI_LANG_EN: AtomicBool = AtomicBool::new(false);

fn win_tr(vi: &'static str, en: &'static str) -> &'static str {
    if UI_LANG_EN.load(Ordering::Acquire) {
        en
    } else {
        vi
    }
}

pub fn set_ui_language(lang: &str) {
    let is_en = lang.trim().eq_ignore_ascii_case("en");
    let prev = UI_LANG_EN.swap(is_en, Ordering::AcqRel);
    if prev != is_en
        && let Ok(guard) = global_tray_slot().lock()
        && let Some(controller) = guard.as_ref()
        && let Some(hwnd) = controller.shared.current_hwnd()
    {
        let _ = unsafe { PostMessageW(Some(hwnd), WM_TRAY_SYNC, WPARAM(0), LPARAM(0)) };
    }
}

/// Returns `true` once if Windows reported a suspend/sleep resume (`WM_POWERBROADCAST`).
pub fn take_power_resumed() -> bool {
    POWER_RESUMED_FLAG.swap(false, Ordering::AcqRel)
}

/// Returns `true` once if Windows reported session lock or system suspend.
pub fn take_os_session_locked_event() -> bool {
    OS_SESSION_LOCKED_PENDING.swap(false, Ordering::AcqRel)
}

type WtsRegisterSessionNotificationFn = unsafe extern "system" fn(HWND, u32) -> BOOL;
type WtsUnRegisterSessionNotificationFn = unsafe extern "system" fn(HWND) -> BOOL;

fn wtsapi32_module() -> Option<windows::Win32::Foundation::HMODULE> {
    unsafe { GetModuleHandleW(w!("wtsapi32.dll")) }
        .or_else(|_| unsafe { LoadLibraryW(w!("wtsapi32.dll")) })
        .ok()
}

fn register_wts_session_notification(hwnd: HWND) -> bool {
    let Some(module) = wtsapi32_module() else {
        return false;
    };
    let Some(proc_addr) = (unsafe {
        GetProcAddress(
            module,
            PCSTR::from_raw(c"WTSRegisterSessionNotification".as_ptr().cast()),
        )
    }) else {
        return false;
    };
    let register_fn = unsafe {
        std::mem::transmute::<
            unsafe extern "system" fn() -> isize,
            WtsRegisterSessionNotificationFn,
        >(proc_addr)
    };
    unsafe { register_fn(hwnd, NOTIFY_FOR_THIS_SESSION) }.as_bool()
}

fn unregister_wts_session_notification(hwnd: HWND) {
    let Ok(module) = (unsafe { GetModuleHandleW(w!("wtsapi32.dll")) }) else {
        return;
    };
    let Some(proc_addr) = (unsafe {
        GetProcAddress(
            module,
            PCSTR::from_raw(c"WTSUnRegisterSessionNotification".as_ptr().cast()),
        )
    }) else {
        return;
    };
    let unregister_fn = unsafe {
        std::mem::transmute::<
            unsafe extern "system" fn() -> isize,
            WtsUnRegisterSessionNotificationFn,
        >(proc_addr)
    };
    let _ = unsafe { unregister_fn(hwnd) };
}

fn push_tray_event(event: TrayEvent) {
    if let Ok(guard) = global_tray_slot().lock()
        && let Some(controller) = guard.as_ref()
        && let Ok(mut state) = controller.shared.state.lock()
    {
        state.events.push_back(event);
    }
}

fn process_toast_activation_with_queue(
    args: &str,
    reply_text: Option<&str>,
    tray_events: Option<&mut VecDeque<TrayEvent>>,
) -> (bool, bool) {
    let Some(action) = parse_toast_activation_args(args, reply_text) else {
        if args.trim().is_empty() {
            if let Some(queue) = tray_events {
                queue.push_back(TrayEvent::ShowWindow);
            } else {
                push_tray_event(TrayEvent::ShowWindow);
            }
            return (true, true);
        }
        return (false, false);
    };
    let should_focus = matches!(
        action,
        ToastAction::FocusThread { .. }
            | ToastAction::OpenCloud
            | ToastAction::OpenFriendRequests
            | ToastAction::OpenZaloUri { .. }
            | ToastAction::OpenGroupInviteLink { .. }
    );
    enqueue_toast_action(action);
    (true, should_focus)
}

fn toast_activator_state() -> &'static Mutex<ToastActivatorComState> {
    TOAST_ACTIVATOR_STATE.get_or_init(|| {
        Mutex::new(ToastActivatorComState {
            cookie: 0,
            registered_com: false,
        })
    })
}

fn is_toast_com_activator_registered() -> bool {
    TOAST_ACTIVATOR_READY.load(Ordering::Acquire)
}

fn is_duplicate_toast_activation(
    args: &str,
    reply_text: Option<&str>,
    now: std::time::Instant,
) -> bool {
    let norm_args = args.trim();
    let norm_reply = reply_text.map(str::trim).filter(|s| !s.is_empty());
    let slot = LAST_TOAST_ACTIVATION.get_or_init(|| Mutex::new(None));
    let Ok(mut guard) = slot.lock() else {
        return false;
    };
    if let Some((prev_args, prev_reply, prev_at)) = guard.as_ref()
        && prev_args == norm_args
        && prev_reply.as_deref() == norm_reply
        && now.saturating_duration_since(*prev_at) < Duration::from_millis(500)
    {
        return true;
    }
    *guard = Some((
        norm_args.to_string(),
        norm_reply.map(str::to_string),
        now,
    ));
    false
}

fn handle_toast_activation(args: &str, reply_text: Option<&str>) -> bool {
    if is_duplicate_toast_activation(args, reply_text, std::time::Instant::now()) {
        return false;
    }
    let (handled, should_focus) = process_toast_activation_with_queue(args, reply_text, None);
    if handled {
        request_ui_repaint();
    }
    if should_focus {
        set_main_window_visible(true);
    }
    handled
}

#[windows_core::implement(INotificationActivationCallback)]
struct ZaloToastActivator;

impl INotificationActivationCallback_Impl for ZaloToastActivator_Impl {
    fn Activate(
        &self,
        _appusermodelid: &PCWSTR,
        invokedargs: &PCWSTR,
        data: *const NOTIFICATION_USER_INPUT_DATA,
        count: u32,
    ) -> windows_core::Result<()> {
        let args = if !invokedargs.is_null() {
            unsafe { invokedargs.to_string() }.unwrap_or_default()
        } else {
            String::new()
        };

        let mut reply_text: Option<String> = None;
        if !data.is_null() && count > 0 {
            let entries = unsafe { std::slice::from_raw_parts(data, count as usize) };
            for entry in entries {
                if entry.Key.is_null() || entry.Value.is_null() {
                    continue;
                }
                let Ok(key) = (unsafe { entry.Key.to_string() }) else {
                    continue;
                };
                if (key == "reply" || key == "quickReply")
                    && let Ok(val) = (unsafe { entry.Value.to_string() })
                {
                    reply_text = Some(val);
                    break;
                }
            }
        }

        let _ = handle_toast_activation(&args, reply_text.as_deref());
        Ok(())
    }
}

#[windows_core::implement(IClassFactory)]
struct ZaloToastActivatorFactory;

impl IClassFactory_Impl for ZaloToastActivatorFactory_Impl {
    fn CreateInstance(
        &self,
        punkouter: windows_core::Ref<'_, IUnknown>,
        riid: *const GUID,
        ppvobject: *mut *mut core::ffi::c_void,
    ) -> windows_core::Result<()> {
        if ppvobject.is_null() || riid.is_null() {
            return Err(E_POINTER.into());
        }
        unsafe { *ppvobject = std::ptr::null_mut() };
        if punkouter.as_ref().is_some() {
            return Err(CLASS_E_NOAGGREGATION.into());
        }
        let activator: INotificationActivationCallback = ZaloToastActivator.into();
        unsafe { activator.query(riid, ppvobject) }.ok()
    }

    fn LockServer(&self, _flock: BOOL) -> windows_core::Result<()> {
        Ok(())
    }
}

pub fn init_toast_com_activator() {
    ensure_aumid_initialized();
    let Ok(mut state) = toast_activator_state().lock() else {
        return;
    };
    if state.cookie != 0 {
        return;
    }

    let hr = unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED) };
    let registered_com = hr == S_OK || hr == S_FALSE;
    if hr.is_err() && hr != RPC_E_CHANGED_MODE {
        return;
    }

    let factory: IClassFactory = ZaloToastActivatorFactory.into();
    let Ok(factory_unk) = factory.cast::<IUnknown>() else {
        if registered_com {
            unsafe { CoUninitialize() };
        }
        return;
    };

    let Ok(cookie) = (unsafe {
        CoRegisterClassObject(
            &ZALO_TOAST_ACTIVATOR_CLSID,
            &factory_unk,
            CLSCTX_LOCAL_SERVER,
            REGCLS_MULTIPLEUSE,
        )
    }) else {
        if registered_com {
            unsafe { CoUninitialize() };
        }
        return;
    };

    state.cookie = cookie;
    state.registered_com = registered_com;
    TOAST_ACTIVATOR_READY.store(true, Ordering::Release);
}

pub fn shutdown_toast_com_activator() {
    let Ok(mut state) = toast_activator_state().lock() else {
        return;
    };
    TOAST_ACTIVATOR_READY.store(false, Ordering::Release);
    let cookie = std::mem::take(&mut state.cookie);
    let registered_com = std::mem::take(&mut state.registered_com);
    if cookie != 0 {
        let _ = unsafe { CoRevokeClassObject(cookie) };
    }
    if registered_com {
        unsafe { CoUninitialize() };
    }
}

struct ToastComGuard {
    should_uninit: bool,
}

impl ToastComGuard {
    fn init() -> Self {
        let hr = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) };
        // Only uninitialize when S_OK/S_FALSE succeeded; RPC_E_CHANGED_MODE means STA already active.
        let _ = RPC_E_CHANGED_MODE;
        Self {
            should_uninit: hr == S_OK || hr == S_FALSE,
        }
    }
}

impl Drop for ToastComGuard {
    fn drop(&mut self) {
        if self.should_uninit {
            unsafe { CoUninitialize() };
        }
    }
}

/// Displays a native Windows toast notification via WinRT `ToastNotificationManager`.
/// Returns `false` if AUMID or WinRT toast delivery fails so the caller can fall back to the tray balloon.
pub fn show_winrt_toast(
    title: &str,
    body: &str,
    avatar_path: Option<&Path>,
    image_path: Option<&Path>,
) -> bool {
    show_winrt_toast_for_thread(title, body, avatar_path, image_path, None, 0, false)
}

fn dispatch_winrt_toast_xml(xml: &str, group: Option<&str>, tag: Option<&str>) -> bool {
    let _com_guard = ToastComGuard::init();
    ensure_aumid_initialized();

    let Ok(doc) = XmlDocument::new() else {
        return false;
    };
    if doc.LoadXml(&HSTRING::from(xml)).is_err() {
        return false;
    }
    let Ok(toast) = ToastNotification::CreateToastNotification(&doc) else {
        return false;
    };

    if let Some(g) = group.map(str::trim).filter(|s| !s.is_empty()) {
        let _ = toast.SetGroup(&HSTRING::from(sanitize_toast_id(g)));
    }
    if let Some(t) = tag.map(str::trim).filter(|s| !s.is_empty()) {
        let _ = toast.SetTag(&HSTRING::from(sanitize_toast_id(t)));
    }

    if !is_toast_com_activator_registered() {
        let handler = TypedEventHandler::<ToastNotification, IInspectable>::new(|_sender, args| {
            if let Some(inspectable) = args.as_ref()
                && let Ok(activated) = inspectable.cast::<ToastActivatedEventArgs>()
            {
                let arg_str = activated.Arguments().map(|h| h.to_string()).unwrap_or_default();
                let reply_text = activated
                    .UserInput()
                    .ok()
                    .and_then(|inputs| inputs.Lookup(&HSTRING::from("reply")).ok())
                    .and_then(|val| val.cast::<IPropertyValue>().ok())
                    .and_then(|pv| pv.GetString().ok())
                    .map(|h| h.to_string());
                let _ = handle_toast_activation(&arg_str, reply_text.as_deref());
            }
            Ok(())
        });
        let _ = toast.Activated(&handler);
    }

    let Ok(notifier) =
        ToastNotificationManager::CreateToastNotifierWithId(&HSTRING::from(ZALO_TOAST_AUMID))
    else {
        return false;
    };
    if notifier.Show(&toast).is_err() {
        return false;
    }

    let retired = active_toasts_slot().lock().ok().and_then(|mut ring| {
        let old = if ring.len() >= MAX_ACTIVE_TOASTS {
            ring.pop_front()
        } else {
            None
        };
        ring.push_back(toast);
        old
    });
    drop(retired);
    true
}

fn thread_toast_group_and_tag(thread_type: i32, thread_id: Option<&str>) -> (String, String) {
    match thread_id.map(str::trim).filter(|s| !s.is_empty()) {
        Some(tid) => {
            let group = thread_toast_group(thread_type, tid);
            let tag = sanitize_toast_id(&group);
            (group, tag)
        }
        None => ("general".to_string(), sanitize_toast_id("general_msg")),
    }
}

fn dispatch_winrt_toast_for_thread_only(
    title: &str,
    body: &str,
    avatar_path: Option<&Path>,
    image_path: Option<&Path>,
    thread_id: Option<&str>,
    thread_type: i32,
    allow_quick_reply: bool,
) -> bool {
    let xml = build_winrt_toast_xml_for_thread(
        title,
        body,
        avatar_path,
        image_path,
        thread_id,
        thread_type,
        allow_quick_reply,
    );
    let (group, tag) = thread_toast_group_and_tag(thread_type, thread_id);
    dispatch_winrt_toast_xml(&xml, Some(&group), Some(&tag))
}

pub fn show_winrt_toast_for_thread(
    title: &str,
    body: &str,
    avatar_path: Option<&Path>,
    image_path: Option<&Path>,
    thread_id: Option<&str>,
    thread_type: i32,
    allow_quick_reply: bool,
) -> bool {
    let clean_tid = thread_id.map(str::trim).filter(|s| !s.is_empty());
    let popup_payload = super::notify_popup_win::PopupNotificationPayload {
        title: title.to_string(),
        body: body.to_string(),
        avatar_path: avatar_path.map(Path::to_path_buf),
        group: clean_tid.map(|tid| thread_toast_group(thread_type, tid)),
        click_action: match clean_tid {
            Some(tid) => super::notify_popup_win::PopupClickAction::FocusThread {
                thread_id: tid.to_string(),
                thread_type,
            },
            None => super::notify_popup_win::PopupClickAction::ShowWindow,
        },
    };
    if super::notify_popup_win::show(popup_payload) {
        return true;
    }
    dispatch_winrt_toast_for_thread_only(
        title,
        body,
        avatar_path,
        image_path,
        thread_id,
        thread_type,
        allow_quick_reply,
    )
}

fn window_class_name(hwnd: HWND) -> String {
    let mut class_buf = [0u16; 128];
    let len = unsafe { GetClassNameW(hwnd, &mut class_buf) };
    if len <= 0 {
        return String::new();
    }
    let len_usize = usize::try_from(len).unwrap_or(0).min(class_buf.len());
    String::from_utf16_lossy(&class_buf[..len_usize])
}

fn is_ignored_helper_window_class(cls: &str) -> bool {
    let trimmed = cls.trim();
    let lower = trimmed.to_ascii_lowercase();
    lower.is_empty()
        || lower.starts_with("wgpu")
        || trimmed.eq_ignore_ascii_case(super::notify_popup_win::NOTIFY_POPUP_CLASS_NAME)
        || matches!(
            lower.as_str(),
            "zalorusttraywindowclass" | "winit thread event target" | "ime" | "msctfime ui"
        )
}

fn window_title(hwnd: HWND) -> String {
    if is_ignored_helper_window_class(&window_class_name(hwnd)) {
        return String::new();
    }
    let mut title_buf = [0u16; 512];
    let mut win_pid = 0u32;
    let win_tid = unsafe { GetWindowThreadProcessId(hwnd, Some(&mut win_pid)) };
    if win_pid != std::process::id() || win_tid == unsafe { GetCurrentThreadId() } {
        let len = unsafe { GetWindowTextW(hwnd, &mut title_buf) };
        if len <= 0 {
            return String::new();
        }
        let len_usize = usize::try_from(len).unwrap_or(0).min(title_buf.len());
        return String::from_utf16_lossy(&title_buf[..len_usize]);
    }

    let mut written = 0usize;
    let res = unsafe {
        SendMessageTimeoutW(
            hwnd,
            WM_GETTEXT,
            WPARAM(title_buf.len()),
            LPARAM(title_buf.as_mut_ptr() as isize),
            SMTO_ABORTIFHUNG,
            50,
            Some(&mut written),
        )
    };
    if res.0 == 0 || written == 0 {
        return String::new();
    }
    let len_usize = written.min(title_buf.len().saturating_sub(1));
    String::from_utf16_lossy(&title_buf[..len_usize])
}

fn current_exe_filename_lower() -> String {
    std::env::current_exe()
        .ok()
        .and_then(|p| {
            p.file_name()
                .map(|name| name.to_string_lossy().to_ascii_lowercase())
        })
        .filter(|name| !name.is_empty())
        .unwrap_or_else(|| "zalorust.exe".to_string())
}

fn is_matching_exe_process(pid: u32, expected_exe_lower: &str) -> bool {
    let Ok(handle) = (unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid) }) else {
        return false;
    };
    let mut buf = [0u16; 512];
    let mut len = u32::try_from(buf.len()).unwrap_or(512);
    let ok = unsafe {
        QueryFullProcessImageNameW(
            handle,
            PROCESS_NAME_WIN32,
            PWSTR(buf.as_mut_ptr()),
            &mut len,
        )
    }
    .is_ok();
    let _ = unsafe { CloseHandle(handle) };
    if !ok || len == 0 {
        return false;
    }
    let exe_path = String::from_utf16_lossy(&buf[..usize::try_from(len).unwrap_or(0)]);
    Path::new(&exe_path)
        .file_name()
        .and_then(|name| name.to_str())
        .is_some_and(|name| name.to_ascii_lowercase() == expected_exe_lower)
}

struct ExistingWindowSearch {
    current_pid: u32,
    expected_exe_lower: String,
    visible_match: Option<(u32, HWND)>,
    hidden_match: Option<(u32, HWND)>,
    tray_matches: Vec<(u32, HWND)>,
}

fn find_existing_zalo_windows() -> ExistingWindowSearch {
    unsafe extern "system" fn enum_proc(hwnd: HWND, lparam: LPARAM) -> BOOL {
        let state = unsafe { &mut *(lparam.0 as *mut ExistingWindowSearch) };
        let mut win_pid = 0u32;
        unsafe { GetWindowThreadProcessId(hwnd, Some(&mut win_pid)) };
        if win_pid == 0 || win_pid == state.current_pid {
            return BOOL(1);
        }
        let cls = window_class_name(hwnd);
        if cls.eq_ignore_ascii_case("ZaloRustTrayWindowClass") {
            if is_matching_exe_process(win_pid, &state.expected_exe_lower) {
                state.tray_matches.push((win_pid, hwnd));
            }
            return BOOL(1);
        }
        if is_ignored_helper_window_class(&cls) {
            return BOOL(1);
        }
        let title = window_title(hwnd);
        if !is_main_zalo_window_title(&title)
            || !is_matching_exe_process(win_pid, &state.expected_exe_lower)
        {
            return BOOL(1);
        }
        if unsafe { IsWindowVisible(hwnd).as_bool() } {
            if state.visible_match.is_none() {
                state.visible_match = Some((win_pid, hwnd));
            }
            return BOOL(1);
        }
        if state.hidden_match.is_none() {
            state.hidden_match = Some((win_pid, hwnd));
        }
        BOOL(1)
    }

    let mut state = ExistingWindowSearch {
        current_pid: std::process::id(),
        expected_exe_lower: current_exe_filename_lower(),
        visible_match: None,
        hidden_match: None,
        tray_matches: Vec::new(),
    };
    let _ = unsafe {
        EnumWindows(
            Some(enum_proc),
            LPARAM(&mut state as *mut ExistingWindowSearch as isize),
        )
    };
    state
}

fn focus_existing_zalo_windows(state: &ExistingWindowSearch, send_show_to_tray: bool) {
    if let Some((target_pid, hwnd)) = state.visible_match.or(state.hidden_match) {
        let _ = unsafe { AllowSetForegroundWindow(target_pid) };
        activate_window_foreground(hwnd);
        if send_show_to_tray
            && let Some((_, tray_hwnd)) = state
                .tray_matches
                .iter()
                .copied()
                .find(|(pid, _)| *pid == target_pid)
                .or_else(|| state.tray_matches.first().copied())
        {
            let _ = unsafe {
                PostMessageW(
                    Some(tray_hwnd),
                    WM_TRAY_SHOW_WINDOW,
                    WPARAM(TRAY_SHOW_MAGIC),
                    LPARAM(0),
                )
            };
        }
    } else if send_show_to_tray && let Some((pid, tray_hwnd)) = state.tray_matches.first().copied() {
        let _ = unsafe { AllowSetForegroundWindow(pid) };
        let _ = unsafe {
            PostMessageW(
                Some(tray_hwnd),
                WM_TRAY_SHOW_WINDOW,
                WPARAM(TRAY_SHOW_MAGIC),
                LPARAM(0),
            )
        };
    }
}

fn collect_launch_action_args() -> Vec<String> {
    std::env::args()
        .skip(1)
        .map(|a| a.trim().to_string())
        .filter(|a| !a.is_empty() && !parse_launch_action_args([a.as_str()]).is_empty())
        .collect()
}

fn forward_launch_actions_to_existing(state: &ExistingWindowSearch, action_args: &[String]) {
    if action_args.is_empty() {
        focus_existing_zalo_windows(state, true);
        return;
    }

    let payload = action_args.join("\n");
    let target_tray = state.visible_match.or(state.hidden_match).and_then(|(pid, _)| {
        state
            .tray_matches
            .iter()
            .copied()
            .find(|(t_pid, _)| *t_pid == pid)
    }).or_else(|| state.tray_matches.first().copied());

    if let Some((target_pid, tray_hwnd)) = target_tray {
        let _ = unsafe { AllowSetForegroundWindow(target_pid) };
        let mut bytes = payload.into_bytes();
        let cds = COPYDATASTRUCT {
            dwData: COPYDATA_LAUNCH_ACTIONS_MAGIC,
            cbData: u32::try_from(bytes.len()).unwrap_or(0),
            lpData: bytes.as_mut_ptr().cast(),
        };
        let _ = unsafe {
            SendMessageTimeoutW(
                tray_hwnd,
                WM_COPYDATA,
                WPARAM(0),
                LPARAM(&cds as *const COPYDATASTRUCT as isize),
                SMTO_ABORTIFHUNG,
                1500,
                None,
            )
        };
        focus_existing_zalo_windows(state, false);
    } else {
        focus_existing_zalo_windows(state, true);
    }
}

fn forward_args_to_existing_instance(action_args: &[String]) {
    let mut existing = find_existing_zalo_windows();
    for attempt in 0..10 {
        let ready = if action_args.is_empty() {
            !existing.tray_matches.is_empty()
                || existing.visible_match.is_some()
                || existing.hidden_match.is_some()
        } else {
            !existing.tray_matches.is_empty()
        };
        if ready || attempt == 9 {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(50));
        existing = find_existing_zalo_windows();
    }
    forward_launch_actions_to_existing(&existing, action_args);
}

pub fn acquire_single_instance() -> Option<SingleInstanceGuard> {
    let handle = match unsafe { CreateMutexW(None, false, w!("Local\\ZaloRustSingleInstanceMutex")) } {
        Ok(h) => h,
        Err(_) => {
            for action in parse_launch_action_args(std::env::args().skip(1)) {
                enqueue_toast_action(action);
            }
            return Some(SingleInstanceGuard(HANDLE::default()));
        }
    };
    if unsafe { GetLastError() } == ERROR_ALREADY_EXISTS {
        let _ = unsafe { CloseHandle(handle) };
        let action_args = collect_launch_action_args();
        forward_args_to_existing_instance(&action_args);
        return None;
    }
    for action in parse_launch_action_args(std::env::args().skip(1)) {
        enqueue_toast_action(action);
    }
    Some(SingleInstanceGuard(handle))
}

fn to_wide_null(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

struct PropVariantGuard(PROPVARIANT);

impl Drop for PropVariantGuard {
    fn drop(&mut self) {
        let _ = unsafe { PropVariantClear(&mut self.0) };
    }
}

struct CoTaskMemRawGuard(*mut core::ffi::c_void);

impl Drop for CoTaskMemRawGuard {
    fn drop(&mut self) {
        if !self.0.is_null() {
            unsafe { CoTaskMemFree(Some(self.0)) };
        }
    }
}

fn known_folder_path(folder_id: &GUID, label: &str) -> Result<PathBuf> {
    let pointer = unsafe { SHGetKnownFolderPath(folder_id, KF_FLAG_DEFAULT, None) }
        .with_context(|| format!("SHGetKnownFolderPath({label})"))?;
    let _guard = CoTaskMemRawGuard(pointer.0.cast());
    if pointer.is_null() {
        return Err(anyhow!("Windows không trả về thư mục {label}"));
    }
    let path = unsafe { pointer.to_string() }
        .with_context(|| format!("Đường dẫn thư mục {label} không hợp lệ"))?;
    Ok(PathBuf::from(path))
}

fn shell_link_idlist_path(link: &IShellLinkW) -> Option<PathBuf> {
    let pidl: *mut ITEMIDLIST = unsafe { link.GetIDList() }.ok()?;
    if pidl.is_null() {
        return None;
    }
    let _guard = CoTaskMemRawGuard(pidl.cast());
    let mut buf = [0u16; 1024];
    if !unsafe { SHGetPathFromIDListEx(pidl, &mut buf, GPFIDL_DEFAULT) }.as_bool() {
        return None;
    }
    let end = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
    if end == 0 {
        return None;
    }
    let raw = String::from_utf16_lossy(&buf[..end]);
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        None
    } else {
        Some(PathBuf::from(trimmed))
    }
}

fn propvariant_from_str_lpwstr(s: &str) -> PropVariantGuard {
    let wide = to_wide_null(s);
    let byte_len = wide.len() * std::mem::size_of::<u16>();
    let ptr = unsafe { CoTaskMemAlloc(byte_len) }.cast::<u16>();
    if ptr.is_null() {
        return PropVariantGuard(PROPVARIANT::default());
    }
    unsafe {
        std::ptr::copy_nonoverlapping(wide.as_ptr(), ptr, wide.len());
        PropVariantGuard(PROPVARIANT {
            Anonymous: PROPVARIANT_0 {
                Anonymous: std::mem::ManuallyDrop::new(PROPVARIANT_0_0 {
                    vt: VT_LPWSTR,
                    wReserved1: 0,
                    wReserved2: 0,
                    wReserved3: 0,
                    Anonymous: PROPVARIANT_0_0_0 {
                        pwszVal: PWSTR(ptr),
                    },
                }),
            },
        })
    }
}

fn propvariant_from_clsid(guid: GUID) -> PropVariantGuard {
    let ptr = unsafe { CoTaskMemAlloc(std::mem::size_of::<GUID>()) }.cast::<GUID>();
    if ptr.is_null() {
        return PropVariantGuard(PROPVARIANT::default());
    }
    unsafe {
        std::ptr::write(ptr, guid);
        PropVariantGuard(PROPVARIANT {
            Anonymous: PROPVARIANT_0 {
                Anonymous: std::mem::ManuallyDrop::new(PROPVARIANT_0_0 {
                    vt: VT_CLSID,
                    wReserved1: 0,
                    wReserved2: 0,
                    wReserved3: 0,
                    Anonymous: PROPVARIANT_0_0_0 { puuid: ptr },
                }),
            },
        })
    }
}

fn toast_activator_local_server_subkey() -> String {
    format!("Software\\Classes\\CLSID\\{ZALO_TOAST_ACTIVATOR_CLSID_STR}\\LocalServer32")
}

fn format_local_server32_command(exe_clean: &str) -> String {
    format!("\"{exe_clean}\"")
}

fn ensure_toast_activator_clsid_registry(exe_clean: &str) {
    let subkey = toast_activator_local_server_subkey();
    let subkey_w = to_wide_null(&subkey);
    let command = format_local_server32_command(exe_clean);
    let _ = reg_write_sz(PCWSTR(subkey_w.as_ptr()), PCWSTR::null(), &command);
}

fn create_jump_list_link(exe_path_clean: &str, args: &str, title: &str) -> Option<IShellLinkW> {
    let link: IShellLinkW =
        unsafe { CoCreateInstance(&ShellLink, None, CLSCTX_INPROC_SERVER) }.ok()?;
    let exe_w = to_wide_null(exe_path_clean);
    let args_w = to_wide_null(args);
    let title_w = to_wide_null(title);

    unsafe {
        link.SetPath(PCWSTR(exe_w.as_ptr())).ok()?;
        link.SetArguments(PCWSTR(args_w.as_ptr())).ok()?;
        link.SetDescription(PCWSTR(title_w.as_ptr())).ok()?;
        let _ = link.SetIconLocation(PCWSTR(exe_w.as_ptr()), 0);
    }

    let store: IPropertyStore = link.cast().ok()?;
    let propvar = propvariant_from_str_lpwstr(title);
    unsafe {
        store.SetValue(&PKEY_TITLE, &propvar.0).ok()?;
        store.Commit().ok()?;
    }
    Some(link)
}

fn start_menu_shortcut_matches(lnk_path: &Path, expected_exe_clean: &str) -> bool {
    if !lnk_path.is_file() {
        return false;
    }
    let Ok(link) =
        (unsafe { CoCreateInstance::<_, IShellLinkW>(&ShellLink, None, CLSCTX_INPROC_SERVER) })
    else {
        return false;
    };
    let Ok(persist) = link.cast::<IPersistFile>() else {
        return false;
    };
    let lnk_str = lnk_path.to_string_lossy();
    let lnk_w = to_wide_null(&lnk_str);
    if unsafe { persist.Load(PCWSTR(lnk_w.as_ptr()), STGM_READ) }.is_err() {
        return false;
    }
    let Some(target) = shell_link_idlist_path(&link) else {
        return false;
    };
    let target_raw = target.to_string_lossy();
    let target_clean = target_raw.strip_prefix(r"\\?\").unwrap_or(&target_raw);
    if !target_clean.eq_ignore_ascii_case(expected_exe_clean) {
        return false;
    }

    let Ok(store) = link.cast::<IPropertyStore>() else {
        return false;
    };
    let Ok(pv) = (unsafe { store.GetValue(&PKEY_APP_USER_MODEL_ID) }) else {
        return false;
    };
    let pv_guard = PropVariantGuard(pv);
    let (vt, pwsz) = unsafe {
        let inner = &pv_guard.0.Anonymous.Anonymous;
        (inner.vt, inner.Anonymous.pwszVal)
    };
    if !(vt == VT_LPWSTR && !pwsz.is_null() && unsafe { pwsz.to_string() }.is_ok_and(|s| s == ZALO_TOAST_AUMID)) {
        return false;
    }

    let Ok(clsid_pv) = (unsafe { store.GetValue(&PKEY_APP_USER_MODEL_TOAST_ACTIVATOR_CLSID) }) else {
        return false;
    };
    let clsid_guard = PropVariantGuard(clsid_pv);
    let (clsid_vt, puuid) = unsafe {
        let inner = &clsid_guard.0.Anonymous.Anonymous;
        (inner.vt, inner.Anonymous.puuid)
    };
    clsid_vt == VT_CLSID && !puuid.is_null() && unsafe { *puuid } == ZALO_TOAST_ACTIVATOR_CLSID
}

pub fn ensure_start_menu_aumid_shortcut() {
    let Ok(exe_clean) = current_exe_clean_path() else {
        return;
    };
    ensure_toast_activator_clsid_registry(&exe_clean);
    let programs_dir = known_folder_path(&FOLDERID_Programs, "Programs").or_else(|_| {
        std::env::var_os("APPDATA")
            .map(|root| PathBuf::from(root).join("Microsoft\\Windows\\Start Menu\\Programs"))
            .ok_or_else(|| anyhow!("Không tìm thấy thư mục Programs"))
    });
    let Ok(programs_dir) = programs_dir else {
        return;
    };
    let lnk_path = programs_dir.join("ZaloRust.lnk");

    let _com = ToastComGuard::init();
    if start_menu_shortcut_matches(&lnk_path, &exe_clean) {
        return;
    }
    if let Some(parent) = lnk_path.parent() {
        let _ = std::fs::create_dir_all(parent);
    }

    let Ok(link) =
        (unsafe { CoCreateInstance::<_, IShellLinkW>(&ShellLink, None, CLSCTX_INPROC_SERVER) })
    else {
        return;
    };
    let exe_w = to_wide_null(&exe_clean);
    let desc_w = to_wide_null("Zalo");
    unsafe {
        if link.SetPath(PCWSTR(exe_w.as_ptr())).is_err() {
            return;
        }
        let _ = link.SetDescription(PCWSTR(desc_w.as_ptr()));
        let _ = link.SetIconLocation(PCWSTR(exe_w.as_ptr()), 0);
    }

    let Ok(store) = link.cast::<IPropertyStore>() else {
        return;
    };
    let aumid_pv = propvariant_from_str_lpwstr(ZALO_TOAST_AUMID);
    let clsid_pv = propvariant_from_clsid(ZALO_TOAST_ACTIVATOR_CLSID);
    unsafe {
        if store.SetValue(&PKEY_APP_USER_MODEL_ID, &aumid_pv.0).is_err() {
            return;
        }
        if store
            .SetValue(&PKEY_APP_USER_MODEL_TOAST_ACTIVATOR_CLSID, &clsid_pv.0)
            .is_err()
        {
            return;
        }
        if store.Commit().is_err() {
            return;
        }
    }

    let Ok(persist) = link.cast::<IPersistFile>() else {
        return;
    };
    let lnk_str = lnk_path.to_string_lossy();
    let lnk_w = to_wide_null(&lnk_str);
    let _ = unsafe { persist.Save(PCWSTR(lnk_w.as_ptr()), true) };
}

fn collect_removed_jump_list_args(removed: &IObjectArray) -> Vec<String> {
    let mut out = Vec::new();
    let count = unsafe { removed.GetCount() }.unwrap_or(0);
    for idx in 0..count {
        if let Ok(link) = unsafe { removed.GetAt::<IShellLinkW>(idx) } {
            let mut buf = [0u16; 512];
            if unsafe { link.GetArguments(&mut buf) }.is_ok() {
                let end = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
                let arg = String::from_utf16_lossy(&buf[..end]).trim().to_string();
                if !arg.is_empty() {
                    out.push(arg);
                }
            }
        }
    }
    out
}

fn append_jump_list_category(
    cdl: &ICustomDestinationList,
    category_title: PCWSTR,
    exe_path_clean: &str,
    items: &[(String, String)],
    removed_args: &[String],
) -> bool {
    let col_res: std::result::Result<IObjectCollection, _> =
        unsafe { CoCreateInstance(&EnumerableObjectCollection, None, CLSCTX_INPROC_SERVER) };
    let Ok(col) = col_res else {
        return false;
    };

    let mut added = 0usize;
    for (args, title) in items {
        if removed_args.iter().any(|r| r == args) {
            continue;
        }
        let Some(link) = create_jump_list_link(exe_path_clean, args, title) else {
            continue;
        };
        if let Ok(unk) = link.cast::<IUnknown>()
            && unsafe { col.AddObject(&unk) }.is_ok()
        {
            added += 1;
        }
    }
    if added == 0 {
        return true;
    }

    let Ok(arr) = col.cast::<IObjectArray>() else {
        return false;
    };
    unsafe { cdl.AppendCategory(category_title, &arr) }.is_ok()
}

pub fn update_windows_jump_list(recent: &[(String, i32, String)]) {
    let Ok(exe_path) = std::env::current_exe() else {
        return;
    };
    let raw_exe = exe_path.to_string_lossy();
    let exe_clean = raw_exe.strip_prefix(r"\\?\").unwrap_or(&raw_exe);
    if exe_clean.is_empty() {
        return;
    }

    let _com = ToastComGuard::init();
    ensure_aumid_initialized();

    let cdl_res: std::result::Result<ICustomDestinationList, _> =
        unsafe { CoCreateInstance(&DestinationList, None, CLSCTX_INPROC_SERVER) };
    let Ok(cdl) = cdl_res else {
        return;
    };

    let _ = unsafe { cdl.SetAppID(w!("ZaloRust.Desktop")) };
    let mut min_slots = 0u32;
    let removed_res: std::result::Result<IObjectArray, _> =
        unsafe { cdl.BeginList(&mut min_slots) };
    let Ok(removed) = removed_res else {
        return;
    };
    let removed_args = collect_removed_jump_list_args(&removed);

    let utility_items = vec![
        (
            "--action=cloud".to_string(),
            win_tr("Cloud của tôi", "My Cloud").to_string(),
        ),
        (
            "--action=lock".to_string(),
            win_tr("Khóa Zalo", "Lock Zalo").to_string(),
        ),
    ];
    let utilities_cat = to_wide_null(win_tr("Tiện ích", "Utilities"));
    if !append_jump_list_category(
        &cdl,
        PCWSTR(utilities_cat.as_ptr()),
        exe_clean,
        &utility_items,
        &removed_args,
    ) {
        let _ = unsafe { cdl.AbortList() };
        return;
    }

    let recent_items: Vec<(String, String)> = recent
        .iter()
        .filter_map(|(tid, ttype, title)| {
            let clean_tid = tid.trim().replace('"', "");
            if clean_tid.is_empty() {
                return None;
            }
            let clean_title = if title.trim().is_empty() {
                clean_tid.clone()
            } else {
                title.trim().to_string()
            };
            Some((format!("--open-thread={ttype}:{clean_tid}"), clean_title))
        })
        .take(5)
        .collect();

    let recent_cat = to_wide_null(win_tr("Gần đây", "Recent"));
    if !recent_items.is_empty()
        && !append_jump_list_category(
            &cdl,
            PCWSTR(recent_cat.as_ptr()),
            exe_clean,
            &recent_items,
            &removed_args,
        )
    {
        let _ = unsafe { cdl.AbortList() };
        return;
    }

    let _ = unsafe { cdl.CommitList() };
}

fn fonts_dir() -> Result<PathBuf> {
    known_folder_path(&FOLDERID_Fonts, "phông chữ")
}

pub fn load_vietnamese_fonts(ctx: &egui::Context) -> Result<()> {
    MAIN_UI_TID.store(unsafe { GetCurrentThreadId() }, Ordering::Release);
    set_repaint_ctx(ctx);

    let dir = fonts_dir()?;
    let segoe_path = dir.join("segoeui.ttf");
    let segoe_bytes = std::fs::read(&segoe_path)
        .with_context(|| format!("Không đọc được phông chữ {}", segoe_path.display()))?;

    let mut fonts = egui::FontDefinitions::default();
    fonts.font_data.insert(
        "Segoe UI".into(),
        Arc::new(egui::FontData::from_owned(segoe_bytes)),
    );
    fonts
        .families
        .entry(egui::FontFamily::Proportional)
        .or_default()
        .insert(0, "Segoe UI".into());
    fonts
        .families
        .entry(egui::FontFamily::Monospace)
        .or_default()
        .push("Segoe UI".into());

    let mut fallback_names: Vec<String> = Vec::new();
    let (emoji_name, emoji_file) = ("Segoe UI Emoji", "seguiemj.ttf");
    let emoji_path = dir.join(emoji_file);
    if let Ok(bytes) = std::fs::read(&emoji_path) {
        fonts.font_data.insert(
            emoji_name.into(),
            Arc::new(egui::FontData::from_owned(bytes)),
        );
        let prop = fonts
            .families
            .entry(egui::FontFamily::Proportional)
            .or_default();
        let insert_idx = usize::from(!prop.is_empty());
        prop.insert(insert_idx, emoji_name.into());
        fonts
            .families
            .entry(egui::FontFamily::Monospace)
            .or_default()
            .push(emoji_name.into());
        fallback_names.push(emoji_name.into());
    }

    let (symbol_name, symbol_file) = ("Segoe UI Symbol", "seguisym.ttf");
    let symbol_path = dir.join(symbol_file);
    if let Ok(bytes) = std::fs::read(&symbol_path) {
        fonts.font_data.insert(
            symbol_name.into(),
            Arc::new(egui::FontData::from_owned(bytes)),
        );
        fonts
            .families
            .entry(egui::FontFamily::Proportional)
            .or_default()
            .push(symbol_name.into());
        fonts
            .families
            .entry(egui::FontFamily::Monospace)
            .or_default()
            .push(symbol_name.into());
        fallback_names.push(symbol_name.into());
    }

    for (family_key, font_name, file) in [
        (FONT_SEMIBOLD, "Segoe UI Semibold", "seguisb.ttf"),
        (FONT_BOLD, "Segoe UI Bold", "segoeuib.ttf"),
    ] {
        let mut chain = Vec::with_capacity(4);
        let path = dir.join(file);
        if let Ok(bytes) = std::fs::read(&path) {
            fonts
                .font_data
                .insert(font_name.into(), Arc::new(egui::FontData::from_owned(bytes)));
            chain.push(font_name.into());
        }
        chain.push("Segoe UI".into());
        chain.extend(fallback_names.iter().cloned());
        fonts
            .families
            .insert(egui::FontFamily::Name(family_key.into()), chain);
    }

    ctx.set_fonts(fonts);
    Ok(())
}

pub fn trim_process_memory() {
    let mut stack_heaps = [HANDLE::default(); 64];
    let count = unsafe { GetProcessHeaps(&mut stack_heaps) } as usize;
    let mut dynamic_heaps = Vec::new();
    let heaps: &[HANDLE] = if count == 0 {
        &[]
    } else if count <= stack_heaps.len() {
        &stack_heaps[..count]
    } else {
        dynamic_heaps.resize(count, HANDLE::default());
        let actual = unsafe { GetProcessHeaps(&mut dynamic_heaps) } as usize;
        &dynamic_heaps[..actual.min(dynamic_heaps.len())]
    };
    for &heap in heaps {
        if !heap.is_invalid() {
            let _ = unsafe { HeapCompact(heap, HEAP_NONE) };
        }
    }
    let _ = unsafe {
        SetProcessWorkingSetSizeEx(
            GetCurrentProcess(),
            usize::MAX,
            usize::MAX,
            SETPROCESSWORKINGSETSIZEEX_FLAGS(0),
        )
    };
}

fn cached_main_hwnd(tray_hwnd: Option<HWND>) -> Option<HWND> {
    let raw = MAIN_HWND.load(Ordering::Acquire);
    if raw == 0 {
        return None;
    }
    let hwnd = HWND(raw as *mut core::ffi::c_void);
    if tray_hwnd.is_some_and(|t| t == hwnd) || !unsafe { IsWindow(Some(hwnd)).as_bool() } {
        MAIN_HWND.store(0, Ordering::Release);
        return None;
    }
    Some(hwnd)
}

fn find_own_main_hwnd_with_tray(tray_hwnd: Option<HWND>) -> Option<HWND> {
    if let Some(hwnd) = cached_main_hwnd(tray_hwnd) {
        return Some(hwnd);
    }

    struct SearchState {
        pid: u32,
        tray_hwnd_raw: isize,
        visible_titled: Option<HWND>,
        hidden_titled: Option<HWND>,
    }

    unsafe extern "system" fn enum_proc(hwnd: HWND, lparam: LPARAM) -> BOOL {
        let state = unsafe { &mut *(lparam.0 as *mut SearchState) };
        if hwnd.0 as isize == state.tray_hwnd_raw {
            return BOOL(1);
        }
        let mut win_pid = 0u32;
        unsafe { GetWindowThreadProcessId(hwnd, Some(&mut win_pid)) };
        if win_pid != state.pid {
            return BOOL(1);
        }
        if is_ignored_helper_window_class(&window_class_name(hwnd)) {
            return BOOL(1);
        }
        let title = window_title(hwnd);
        if !is_main_zalo_window_title(&title) {
            return BOOL(1);
        }
        if unsafe { IsWindowVisible(hwnd).as_bool() } {
            state.visible_titled = Some(hwnd);
            return BOOL(0);
        }
        if state.hidden_titled.is_none() {
            state.hidden_titled = Some(hwnd);
        }
        BOOL(1)
    }

    let tray_raw = tray_hwnd
        .map(|h| h.0 as isize)
        .or_else(|| {
            global_tray_slot()
                .lock()
                .ok()
                .and_then(|g| g.as_ref().map(|c| c.shared.hwnd.load(Ordering::Acquire)))
        })
        .unwrap_or(0);

    let mut state = SearchState {
        pid: std::process::id(),
        tray_hwnd_raw: tray_raw,
        visible_titled: None,
        hidden_titled: None,
    };
    let ui_tid = MAIN_UI_TID.load(Ordering::Acquire);
    if ui_tid != 0 {
        let _ = unsafe {
            EnumThreadWindows(
                ui_tid,
                Some(enum_proc),
                LPARAM(&mut state as *mut SearchState as isize),
            )
        };
    } else {
        let _ = unsafe {
            EnumWindows(
                Some(enum_proc),
                LPARAM(&mut state as *mut SearchState as isize),
            )
        };
    }
    let found = state.visible_titled.or(state.hidden_titled);
    if let Some(hwnd) = found {
        MAIN_HWND.store(hwnd.0 as isize, Ordering::Release);
    }
    found
}

fn find_main_app_hwnd() -> Option<HWND> {
    find_own_main_hwnd_with_tray(None)
}

struct ThreadInputAttach {
    from_tid: u32,
    to_tid: u32,
    attached: bool,
}

impl ThreadInputAttach {
    fn attach(from_tid: u32, to_tid: u32) -> Self {
        let attached = from_tid != 0
            && to_tid != 0
            && from_tid != to_tid
            && unsafe { AttachThreadInput(from_tid, to_tid, true).as_bool() };
        Self {
            from_tid,
            to_tid,
            attached,
        }
    }
}

impl Drop for ThreadInputAttach {
    fn drop(&mut self) {
        if self.attached {
            let _ = unsafe { AttachThreadInput(self.from_tid, self.to_tid, false) };
        }
    }
}

fn activate_window_foreground(hwnd: HWND) {
    unsafe {
        if IsIconic(hwnd).as_bool() {
            let _ = ShowWindow(hwnd, SW_RESTORE);
        } else {
            let _ = ShowWindow(hwnd, SW_SHOW);
        }

        let cur_tid = GetCurrentThreadId();
        let fg_hwnd = GetForegroundWindow();
        let fg_tid = if !fg_hwnd.is_invalid() {
            GetWindowThreadProcessId(fg_hwnd, None)
        } else {
            0
        };
        let target_tid = GetWindowThreadProcessId(hwnd, None);

        let _attach_fg = ThreadInputAttach::attach(cur_tid, fg_tid);
        let _attach_target = if target_tid != fg_tid {
            Some(ThreadInputAttach::attach(cur_tid, target_tid))
        } else {
            None
        };

        let _ = BringWindowToTop(hwnd);
        let _ = SetForegroundWindow(hwnd);
    }
}

pub fn is_main_window_foreground() -> bool {
    let Some(main_hwnd) = find_own_main_hwnd_with_tray(None) else {
        return false;
    };
    let fg = unsafe { GetForegroundWindow() };
    !fg.is_invalid() && fg == main_hwnd && !unsafe { IsIconic(main_hwnd).as_bool() }
}

pub fn set_main_window_visible(visible: bool) {
    let Some(hwnd) = find_own_main_hwnd_with_tray(None) else {
        return;
    };
    if visible {
        activate_window_foreground(hwnd);
    } else {
        let _ = unsafe { ShowWindow(hwnd, SW_HIDE) };
    }
}

fn desktop_dpi_scale() -> f32 {
    if let Some(hwnd) = cached_main_hwnd(None) {
        let dpi = unsafe { GetDpiForWindow(hwnd) };
        if dpi > 0 {
            return (dpi as f32 / 96.0).clamp(1.0, 4.0);
        }
    }
    unsafe {
        let hdc = GetDC(None);
        if !hdc.is_invalid() {
            let dpi = GetDeviceCaps(Some(hdc), LOGPIXELSX);
            let _ = ReleaseDC(None, hdc);
            if dpi > 0 {
                return (dpi as f32 / 96.0).clamp(1.0, 4.0);
            }
        }
    }
    1.0
}

fn monitor_dpi_scale(hmonitor: HMONITOR, fallback_scale: f32) -> f32 {
    let mut dpi_x = 0u32;
    let mut dpi_y = 0u32;
    if unsafe { GetDpiForMonitor(hmonitor, MDT_EFFECTIVE_DPI, &mut dpi_x, &mut dpi_y) }.is_ok()
        && dpi_x > 0
    {
        return (dpi_x as f32 / 96.0).clamp(1.0, 4.0);
    }
    fallback_scale
}

#[derive(Clone, Copy)]
struct EnumeratedMonitor {
    rc_work: RECT,
    scale: f32,
    is_primary: bool,
}

fn enumerate_monitors(fallback_scale: f32) -> Vec<EnumeratedMonitor> {
    struct EnumState {
        fallback_scale: f32,
        monitors: Vec<EnumeratedMonitor>,
    }

    unsafe extern "system" fn enum_proc(
        hmonitor: HMONITOR,
        _hdc: HDC,
        _lprect: *mut RECT,
        lparam: LPARAM,
    ) -> BOOL {
        let state = unsafe { &mut *(lparam.0 as *mut EnumState) };
        let mut mi = MONITORINFO {
            cbSize: u32::try_from(std::mem::size_of::<MONITORINFO>()).unwrap_or(0),
            ..Default::default()
        };
        if unsafe { GetMonitorInfoW(hmonitor, &mut mi).as_bool() }
            && mi.rcWork.right > mi.rcWork.left
            && mi.rcWork.bottom > mi.rcWork.top
        {
            let scale = monitor_dpi_scale(hmonitor, state.fallback_scale);
            state.monitors.push(EnumeratedMonitor {
                rc_work: mi.rcWork,
                scale,
                is_primary: (mi.dwFlags & MONITORINFOF_PRIMARY) != 0,
            });
        }
        BOOL(1)
    }

    let mut state = EnumState {
        fallback_scale,
        monitors: Vec::new(),
    };
    let _ = unsafe {
        EnumDisplayMonitors(
            None,
            None,
            Some(enum_proc),
            LPARAM(&mut state as *mut EnumState as isize),
        )
    };
    state.monitors
}

pub(crate) fn clamp_window_geometry_to_monitors(geom: WindowGeometry) -> WindowGeometry {
    let base_scale = desktop_dpi_scale();
    let monitors = enumerate_monitors(base_scale);
    if monitors.is_empty() {
        return geom;
    }

    let primary_idx = monitors
        .iter()
        .position(|m| m.is_primary)
        .unwrap_or(0);

    let chosen = match (geom.x, geom.y) {
        (Some(gx), Some(gy)) => {
            let mut best_overlap_idx: Option<usize> = None;
            let mut best_overlap_area: f32 = 0.0;
            for (idx, m) in monitors.iter().enumerate() {
                let cand_l = gx * m.scale;
                let cand_t = gy * m.scale;
                let cand_r = (gx + geom.width) * m.scale;
                let cand_b = (gy + geom.height) * m.scale;
                let inter_w = (cand_r.min(m.rc_work.right as f32) - cand_l.max(m.rc_work.left as f32)).max(0.0);
                let inter_h = (cand_b.min(m.rc_work.bottom as f32) - cand_t.max(m.rc_work.top as f32)).max(0.0);
                let area = inter_w * inter_h;
                if area > best_overlap_area {
                    best_overlap_area = area;
                    best_overlap_idx = Some(idx);
                }
            }

            if let Some(idx) = best_overlap_idx {
                monitors[idx]
            } else {
                let p_scale = monitors[primary_idx].scale;
                let approx_cx = (gx + geom.width * 0.5) * p_scale;
                let approx_cy = (gy + geom.height * 0.5) * p_scale;
                let mut closest_idx = primary_idx;
                let mut closest_dist2 = f32::INFINITY;
                for (idx, m) in monitors.iter().enumerate() {
                    let m_cx = (m.rc_work.left + m.rc_work.right) as f32 * 0.5;
                    let m_cy = (m.rc_work.top + m.rc_work.bottom) as f32 * 0.5;
                    let dx = approx_cx - m_cx;
                    let dy = approx_cy - m_cy;
                    let dist2 = dx * dx + dy * dy;
                    if dist2 < closest_dist2 {
                        closest_dist2 = dist2;
                        closest_idx = idx;
                    }
                }
                monitors[closest_idx]
            }
        }
        _ => monitors[primary_idx],
    };

    let work_left = chosen.rc_work.left as f32 / chosen.scale;
    let work_top = chosen.rc_work.top as f32 / chosen.scale;
    let work_right = chosen.rc_work.right as f32 / chosen.scale;
    let work_bottom = chosen.rc_work.bottom as f32 / chosen.scale;
    if work_right <= work_left || work_bottom <= work_top {
        return geom;
    }

    geom.clamp_to_work_area(work_left, work_top, work_right, work_bottom)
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

struct GdiBitmapGuard(HBITMAP);
impl Drop for GdiBitmapGuard {
    fn drop(&mut self) {
        if !self.0.is_invalid() {
            let _ = unsafe { DeleteObject(self.0.into()) };
        }
    }
}

struct GdiSelectGuard {
    dc: HDC,
    prev: HGDIOBJ,
}

impl Drop for GdiSelectGuard {
    fn drop(&mut self) {
        if !self.dc.is_invalid() && !self.prev.is_invalid() {
            let _ = unsafe { SelectObject(self.dc, self.prev) };
        }
    }
}

fn overlay_unread_badge_bgra(bgra: &mut [u8], size: usize) {
    if size == 0 || bgra.len() < size * size * 4 {
        return;
    }
    let size_f = size as f32;
    let cx = size_f * 0.75;
    let cy = size_f * 0.25;
    let r_outer = size_f * 0.225;
    let r_inner = size_f * 0.175;

    for y in 0..size {
        for x in 0..size {
            let dx = (x as f32 + 0.5) - cx;
            let dy = (y as f32 + 0.5) - cy;
            let dist = (dx * dx + dy * dy).sqrt();
            let ring_cov = (r_outer - dist + 0.5).clamp(0.0, 1.0);
            if ring_cov <= 0.0 {
                continue;
            }
            let dot_cov = (r_inner - dist + 0.5).clamp(0.0, 1.0);
            let src_b = 255.0 * (1.0 - dot_cov) + 42.0 * dot_cov;
            let src_g = 255.0 * (1.0 - dot_cov) + 42.0 * dot_cov;
            let src_r = 255.0 * (1.0 - dot_cov) + 232.0 * dot_cov;
            let src_a = ring_cov;

            let idx = (y * size + x) * 4;
            let dst_a = f32::from(bgra[idx + 3]) / 255.0;
            let out_a = src_a + dst_a * (1.0 - src_a);
            if out_a <= 1e-5 {
                continue;
            }
            let inv = 1.0 / out_a;
            let blend_dst = dst_a * (1.0 - src_a);
            bgra[idx] = ((src_b * src_a + f32::from(bgra[idx]) * blend_dst) * inv)
                .round()
                .clamp(0.0, 255.0) as u8;
            bgra[idx + 1] = ((src_g * src_a + f32::from(bgra[idx + 1]) * blend_dst) * inv)
                .round()
                .clamp(0.0, 255.0) as u8;
            bgra[idx + 2] = ((src_r * src_a + f32::from(bgra[idx + 2]) * blend_dst) * inv)
                .round()
                .clamp(0.0, 255.0) as u8;
            bgra[idx + 3] = (out_a * 255.0).round().clamp(0.0, 255.0) as u8;
        }
    }
}

fn copy_base_icon_bgra(
    mem_dc: HDC,
    base_hicon: HICON,
    bmi: &mut BITMAPINFO,
    bits_ptr: *mut core::ffi::c_void,
    pixels: &mut [u8],
    hbm_color: HBITMAP,
) {
    const SIZE: i32 = 32;
    let mut icon_info = ICONINFO::default();
    if unsafe { GetIconInfo(base_hicon, &mut icon_info) }.is_ok() {
        let _src_color_guard = GdiBitmapGuard(icon_info.hbmColor);
        let _src_mask_guard = GdiBitmapGuard(icon_info.hbmMask);

        if !icon_info.hbmColor.is_invalid() {
            let mut bm = BITMAP::default();
            let got = unsafe {
                GetObjectW(
                    icon_info.hbmColor.into(),
                    i32::try_from(std::mem::size_of::<BITMAP>()).unwrap_or(0),
                    Some((&mut bm as *mut BITMAP).cast()),
                )
            };
            if got > 0 && bm.bmWidth == SIZE && bm.bmHeight == SIZE {
                let copied = unsafe {
                    GetDIBits(
                        mem_dc,
                        icon_info.hbmColor,
                        0,
                        SIZE as u32,
                        Some(bits_ptr),
                        bmi,
                        DIB_RGB_COLORS,
                    )
                };
                if copied > 0 && pixels.as_chunks::<4>().0.iter().any(|px| px[3] != 0) {
                    return;
                }
            }
        }
    }

    pixels.fill(0);
    let prev = unsafe { SelectObject(mem_dc, hbm_color.into()) };
    if !prev.is_invalid() {
        let _select_guard = GdiSelectGuard { dc: mem_dc, prev };
        let _ = unsafe { DrawIconEx(mem_dc, 0, 0, base_hicon, SIZE, SIZE, 0, None, DI_NORMAL) };
        let _ = unsafe { GdiFlush() };
    }
    for px in pixels.as_chunks_mut::<4>().0 {
        let a = px[3];
        if a > 0 && a < 255 {
            let alpha_u16 = u16::from(a);
            px[0] = ((u16::from(px[0]) * 255) / alpha_u16).min(255) as u8;
            px[1] = ((u16::from(px[1]) * 255) / alpha_u16).min(255) as u8;
            px[2] = ((u16::from(px[2]) * 255) / alpha_u16).min(255) as u8;
        }
    }
}

fn create_hicon_from_dib_bgra(hbm_color: HBITMAP, pixels: &[u8], size: usize) -> Option<HICON> {
    let size_i32 = i32::try_from(size).ok()?;
    let row_bytes = size / 8;
    let mut mask_bits = vec![0u8; row_bytes * size];
    for y in 0..size {
        for x in 0..size {
            if pixels[(y * size + x) * 4 + 3] == 0 {
                mask_bits[y * row_bytes + (x / 8)] |= 0x80 >> (x & 7);
            }
        }
    }

    let hbm_mask = unsafe { CreateBitmap(size_i32, size_i32, 1, 1, Some(mask_bits.as_ptr().cast())) };
    if hbm_mask.is_invalid() {
        return None;
    }
    let _mask_guard = GdiBitmapGuard(hbm_mask);

    let icon_info = ICONINFO {
        fIcon: TRUE,
        xHotspot: 0,
        yHotspot: 0,
        hbmMask: hbm_mask,
        hbmColor: hbm_color,
    };
    unsafe { CreateIconIndirect(&icon_info) }.ok()
}

fn create_badged_tray_icon(base_hicon: HICON) -> Option<HICON> {
    const SIZE: i32 = 32;
    const SIZE_U: usize = 32;

    if base_hicon.is_invalid() {
        return None;
    }

    let screen_dc = unsafe { GetDC(None) };
    if screen_dc.is_invalid() {
        return None;
    }
    let _screen_dc_guard = ScreenDcGuard(screen_dc);

    let mem_dc = unsafe { CreateCompatibleDC(Some(screen_dc)) };
    if mem_dc.is_invalid() {
        return None;
    }
    let _mem_dc_guard = MemDcGuard(mem_dc);

    let mut bmi = BITMAPINFO {
        bmiHeader: BITMAPINFOHEADER {
            biSize: u32::try_from(std::mem::size_of::<BITMAPINFOHEADER>()).unwrap_or(40),
            biWidth: SIZE,
            biHeight: -SIZE,
            biPlanes: 1,
            biBitCount: 32,
            biCompression: BI_RGB.0,
            ..Default::default()
        },
        ..Default::default()
    };

    let mut bits_ptr: *mut core::ffi::c_void = std::ptr::null_mut();
    let hbm_color = unsafe {
        CreateDIBSection(Some(mem_dc), &bmi, DIB_RGB_COLORS, &mut bits_ptr, None, 0)
    }
    .ok()?;
    let _color_guard = GdiBitmapGuard(hbm_color);
    if bits_ptr.is_null() {
        return None;
    }

    let pixels = unsafe { std::slice::from_raw_parts_mut(bits_ptr.cast::<u8>(), SIZE_U * SIZE_U * 4) };
    copy_base_icon_bgra(mem_dc, base_hicon, &mut bmi, bits_ptr, pixels, hbm_color);
    overlay_unread_badge_bgra(pixels, SIZE_U);

    create_hicon_from_dib_bgra(hbm_color, pixels, SIZE_U)
}

fn create_taskbar_badge_icon(unread_count: i32) -> Option<HICON> {
    if unread_count <= 0 {
        return None;
    }
    let (bgra, w, h) = render_taskbar_badge_bgra(unread_count);
    let size_i32 = i32::try_from(w).ok()?;
    let size_u = usize::try_from(w).ok()?;
    if w != h || bgra.len() < size_u * size_u * 4 {
        return None;
    }

    let screen_dc = unsafe { GetDC(None) };
    if screen_dc.is_invalid() {
        return None;
    }
    let _screen_dc_guard = ScreenDcGuard(screen_dc);

    let mem_dc = unsafe { CreateCompatibleDC(Some(screen_dc)) };
    if mem_dc.is_invalid() {
        return None;
    }
    let _mem_dc_guard = MemDcGuard(mem_dc);

    let bmi = BITMAPINFO {
        bmiHeader: BITMAPINFOHEADER {
            biSize: u32::try_from(std::mem::size_of::<BITMAPINFOHEADER>()).unwrap_or(40),
            biWidth: size_i32,
            biHeight: -size_i32,
            biPlanes: 1,
            biBitCount: 32,
            biCompression: BI_RGB.0,
            ..Default::default()
        },
        ..Default::default()
    };

    let mut bits_ptr: *mut core::ffi::c_void = std::ptr::null_mut();
    let hbm_color = unsafe {
        CreateDIBSection(Some(mem_dc), &bmi, DIB_RGB_COLORS, &mut bits_ptr, None, 0)
    }
    .ok()?;
    let _color_guard = GdiBitmapGuard(hbm_color);
    if bits_ptr.is_null() {
        return None;
    }

    let dst = unsafe { std::slice::from_raw_parts_mut(bits_ptr.cast::<u8>(), size_u * size_u * 4) };
    dst.copy_from_slice(&bgra[..size_u * size_u * 4]);
    let _ = unsafe { GdiFlush() };

    create_hicon_from_dib_bgra(hbm_color, dst, size_u)
}

fn with_main_taskbar_list(action: impl FnOnce(&ITaskbarList3, HWND)) {
    let Some(main_hwnd) = find_main_app_hwnd() else {
        return;
    };
    let _com = ToastComGuard::init();
    let taskbar_res: std::result::Result<ITaskbarList3, _> =
        unsafe { CoCreateInstance(&TaskbarList, None, CLSCTX_INPROC_SERVER) };
    let Ok(taskbar) = taskbar_res else {
        return;
    };
    if unsafe { taskbar.HrInit() }.is_err() {
        return;
    }
    action(&taskbar, main_hwnd);
}

fn flash_hwnd_if_background(main_hwnd: HWND) {
    if unsafe { IsWindowVisible(main_hwnd).as_bool() }
        && unsafe { GetForegroundWindow() } != main_hwnd
    {
        let info = FLASHWINFO {
            cbSize: u32::try_from(std::mem::size_of::<FLASHWINFO>()).unwrap_or(0),
            hwnd: main_hwnd,
            dwFlags: FLASHW_ALL | FLASHW_TIMERNOFG,
            uCount: 3,
            dwTimeout: 0,
        };
        let _ = unsafe { FlashWindowEx(&info) };
    }
}

pub fn flash_taskbar_window() {
    let Some(main_hwnd) = cached_main_hwnd(None).or_else(find_main_app_hwnd) else {
        return;
    };
    flash_hwnd_if_background(main_hwnd);
}

pub fn stop_taskbar_flash() {
    let Some(main_hwnd) = cached_main_hwnd(None).or_else(find_main_app_hwnd) else {
        return;
    };
    if !unsafe { IsWindow(Some(main_hwnd)).as_bool() } {
        return;
    }
    let info = FLASHWINFO {
        cbSize: u32::try_from(std::mem::size_of::<FLASHWINFO>()).unwrap_or(0),
        hwnd: main_hwnd,
        dwFlags: FLASHW_STOP,
        uCount: 0,
        dwTimeout: 0,
    };
    let _ = unsafe { FlashWindowEx(&info) };
}

pub fn set_taskbar_unread_badge(unread_count: i32) {
    LAST_TASKBAR_UNREAD.store(unread_count.max(0), Ordering::Release);
    with_main_taskbar_list(|taskbar, main_hwnd| {
        if unread_count <= 0 {
            let _ = unsafe {
                taskbar.SetOverlayIcon(main_hwnd, HICON(std::ptr::null_mut()), PCWSTR::null())
            };
            return;
        }
        let Some(hicon) = create_taskbar_badge_icon(unread_count) else {
            return;
        };
        let label = win_tr("tin nhắn chưa đọc", "unread messages");
        let desc_str = if unread_count > 99 {
            format!("99+ {label}")
        } else {
            format!("{unread_count} {label}")
        };
        let desc = HSTRING::from(desc_str);
        let _ = unsafe { taskbar.SetOverlayIcon(main_hwnd, hicon, &desc) };
        let _ = unsafe { DestroyIcon(hicon) };
    });
}

pub fn set_taskbar_download_progress(progress: Option<f32>, paused: bool) {
    with_main_taskbar_list(|taskbar, main_hwnd| match progress {
        None => {
            let _ = unsafe { taskbar.SetProgressState(main_hwnd, TBPF_NOPROGRESS) };
        }
        Some(p) => {
            let clamped = if p.is_finite() {
                p.clamp(0.0, 1.0)
            } else {
                0.0
            };
            let completed = (clamped * 1000.0) as u64;
            let state = if paused { TBPF_PAUSED } else { TBPF_NORMAL };
            let _ = unsafe { taskbar.SetProgressState(main_hwnd, state) };
            let _ = unsafe { taskbar.SetProgressValue(main_hwnd, completed, 1000) };
        }
    });
}

fn apply_hwnd_capture_protection(hwnd: HWND, protected: bool) {
    let affinity = if protected {
        WDA_EXCLUDEFROMCAPTURE
    } else {
        WDA_NONE
    };
    let _ = unsafe { SetWindowDisplayAffinity(hwnd, affinity) };
}

pub fn set_window_capture_protection(protected: bool) {
    let Some(hwnd) = cached_main_hwnd(None).or_else(find_main_app_hwnd) else {
        return;
    };
    apply_hwnd_capture_protection(hwnd, protected);
}

pub fn set_hwnd_capture_protection(hwnd: isize, protected: bool) {
    if hwnd == 0 {
        return;
    }
    let target = HWND(hwnd as *mut core::ffi::c_void);
    if !unsafe { IsWindow(Some(target)).as_bool() } {
        return;
    }
    apply_hwnd_capture_protection(target, protected);
}

#[repr(C)]
struct AccentPolicy {
    accent_state: u32,
    accent_flags: u32,
    gradient_color: u32,
    animation_id: u32,
}

#[repr(C)]
struct WindowCompositionAttribData {
    attrib: u32,
    pv_data: *mut core::ffi::c_void,
    cb_data: usize,
}

type SetWindowCompositionAttributeFn =
    unsafe extern "system" fn(HWND, *mut WindowCompositionAttribData) -> BOOL;

fn resolve_set_window_composition_attribute() -> Option<SetWindowCompositionAttributeFn> {
    let user32 = unsafe { GetModuleHandleW(w!("user32.dll")) }.ok()?;
    let proc_addr = unsafe {
        GetProcAddress(
            user32,
            PCSTR::from_raw(c"SetWindowCompositionAttribute".as_ptr().cast()),
        )
    }?;
    Some(unsafe {
        std::mem::transmute::<unsafe extern "system" fn() -> isize, SetWindowCompositionAttributeFn>(
            proc_addr,
        )
    })
}

fn apply_accent_policy(hwnd: HWND, accent_state: u32, gradient_color: u32) -> bool {
    const WCA_ACCENT_POLICY: u32 = 19;
    let Some(set_wca) = resolve_set_window_composition_attribute() else {
        return false;
    };
    let mut policy = AccentPolicy {
        accent_state,
        accent_flags: if accent_state == 0 { 0 } else { 2 },
        gradient_color,
        animation_id: 0,
    };
    let mut data = WindowCompositionAttribData {
        attrib: WCA_ACCENT_POLICY,
        pv_data: (&mut policy as *mut AccentPolicy).cast(),
        cb_data: std::mem::size_of::<AccentPolicy>(),
    };
    unsafe { set_wca(hwnd, &mut data) }.as_bool()
}

fn collect_visible_app_hwnds() -> Vec<HWND> {
    struct EnumState {
        pid: u32,
        hwnds: Vec<HWND>,
    }

    unsafe extern "system" fn enum_proc(hwnd: HWND, lparam: LPARAM) -> BOOL {
        let state = unsafe { &mut *(lparam.0 as *mut EnumState) };
        let mut win_pid = 0u32;
        unsafe { GetWindowThreadProcessId(hwnd, Some(&mut win_pid)) };
        if win_pid != state.pid {
            return TRUE;
        }
        if !unsafe { IsWindowVisible(hwnd).as_bool() } {
            return TRUE;
        }
        if is_ignored_helper_window_class(&window_class_name(hwnd)) {
            return TRUE;
        }
        if unsafe { GetWindow(hwnd, GW_OWNER) }.is_ok() {
            return TRUE;
        }
        state.hwnds.push(hwnd);
        TRUE
    }

    let mut state = EnumState {
        pid: unsafe { GetCurrentProcessId() },
        hwnds: Vec::new(),
    };
    let _ = unsafe {
        EnumWindows(
            Some(enum_proc),
            LPARAM(&mut state as *mut EnumState as isize),
        )
    };
    state.hwnds
}

pub fn apply_window_glass_backdrop(dark_mode: bool, glass_enabled: bool) -> usize {
    const ACCENT_DISABLED: u32 = 0;
    const ACCENT_ENABLE_BLURBEHIND: u32 = 3;
    const ACCENT_ENABLE_ACRYLICBLURBEHIND: u32 = 4;

    super::notify_popup_win::set_dark_mode(dark_mode);

    let cache = LAST_APPLIED_BACKDROP_BY_HWND.get_or_init(|| Mutex::new(HashMap::new()));
    if let Ok(mut applied) = cache.lock() {
        applied.retain(|hwnd_raw, _| unsafe { IsWindow(Some(HWND(*hwnd_raw as *mut _))).as_bool() });
    }

    let hwnds = collect_visible_app_hwnds();
    let dark_val = i32::from(dark_mode);
    for &hwnd in &hwnds {
        let hwnd_raw = hwnd.0 as isize;
        if let Ok(applied) = cache.lock()
            && applied.get(&hwnd_raw).copied() == Some((dark_mode, glass_enabled))
        {
            continue;
        }

        let dark_res = unsafe {
            DwmSetWindowAttribute(
                hwnd,
                DWMWA_USE_IMMERSIVE_DARK_MODE,
                (&dark_val as *const i32).cast(),
                std::mem::size_of::<i32>() as u32,
            )
        };
        if dark_res.is_err() {
            let _ = unsafe {
                DwmSetWindowAttribute(
                    hwnd,
                    DWMWINDOWATTRIBUTE(19),
                    (&dark_val as *const i32).cast(),
                    std::mem::size_of::<i32>() as u32,
                )
            };
        }

        let backdrop_res = if glass_enabled {
            let blur_behind = DWM_BLURBEHIND {
                dwFlags: DWM_BB_ENABLE,
                fEnable: BOOL(0),
                ..Default::default()
            };
            let _ = unsafe { DwmEnableBlurBehindWindow(hwnd, &blur_behind) };

            let margins = MARGINS {
                cxLeftWidth: -1,
                cxRightWidth: -1,
                cyTopHeight: -1,
                cyBottomHeight: -1,
            };
            let _ = unsafe { DwmExtendFrameIntoClientArea(hwnd, &margins) };

            let backdrop = DWMSBT_TRANSIENTWINDOW.0 as u32;
            let res = unsafe {
                DwmSetWindowAttribute(
                    hwnd,
                    DWMWA_SYSTEMBACKDROP_TYPE,
                    (&backdrop as *const u32).cast(),
                    std::mem::size_of::<u32>() as u32,
                )
            };
            if res.is_err() {
                let tint = if dark_mode {
                    0x9914_1820u32
                } else {
                    0xA6F2_F5FAu32
                };
                if !apply_accent_policy(hwnd, ACCENT_ENABLE_ACRYLICBLURBEHIND, tint) {
                    let _ = apply_accent_policy(hwnd, ACCENT_ENABLE_BLURBEHIND, tint);
                }
            }
            res
        } else {
            let none_backdrop = DWMSBT_NONE.0 as u32;
            let res = unsafe {
                DwmSetWindowAttribute(
                    hwnd,
                    DWMWA_SYSTEMBACKDROP_TYPE,
                    (&none_backdrop as *const u32).cast(),
                    std::mem::size_of::<u32>() as u32,
                )
            };
            let margins = MARGINS {
                cxLeftWidth: 0,
                cxRightWidth: 0,
                cyTopHeight: 0,
                cyBottomHeight: 0,
            };
            let _ = unsafe { DwmExtendFrameIntoClientArea(hwnd, &margins) };
            if res.is_err() {
                let _ = apply_accent_policy(hwnd, ACCENT_DISABLED, 0);
            }
            res
        };

        let _ = unsafe {
            SetWindowPos(
                hwnd,
                None,
                0,
                0,
                0,
                0,
                SWP_NOMOVE | SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE | SWP_FRAMECHANGED,
            )
        };

        tracing::info!(
            hwnd = hwnd_raw,
            dark_mode,
            glass_enabled,
            backdrop_ok = backdrop_res.is_ok(),
            "Applied window glass backdrop"
        );

        if let Ok(mut applied) = cache.lock() {
            applied.insert(hwnd_raw, (dark_mode, glass_enabled));
        }
    }
    hwnds.len()
}

pub fn find_window_hwnd_by_title_for_current_pid(title: &str) -> Option<isize> {
    let clean = title.trim();
    if clean.is_empty() {
        return None;
    }
    struct TitleSearchState<'a> {
        pid: u32,
        target: &'a str,
        found: Option<HWND>,
    }
    unsafe extern "system" fn enum_proc(hwnd: HWND, lparam: LPARAM) -> BOOL {
        let state = unsafe { &mut *(lparam.0 as *mut TitleSearchState<'_>) };
        let mut win_pid = 0u32;
        unsafe { GetWindowThreadProcessId(hwnd, Some(&mut win_pid)) };
        if win_pid != state.pid {
            return BOOL(1);
        }
        if is_ignored_helper_window_class(&window_class_name(hwnd)) {
            return BOOL(1);
        }
        if window_title(hwnd) == state.target {
            state.found = Some(hwnd);
            return BOOL(0);
        }
        BOOL(1)
    }

    let mut state = TitleSearchState {
        pid: std::process::id(),
        target: clean,
        found: None,
    };
    let ui_tid = MAIN_UI_TID.load(Ordering::Acquire);
    if ui_tid != 0 {
        let _ = unsafe {
            EnumThreadWindows(
                ui_tid,
                Some(enum_proc),
                LPARAM(&mut state as *mut TitleSearchState<'_> as isize),
            )
        };
    } else {
        let _ = unsafe {
            EnumWindows(
                Some(enum_proc),
                LPARAM(&mut state as *mut TitleSearchState<'_> as isize),
            )
        };
    }
    state.found.map(|h| h.0 as isize)
}

fn free_pwstr_global(ptr: PWSTR) {
    if !ptr.is_null() {
        let _ = unsafe { GlobalFree(Some(HGLOBAL(ptr.0.cast()))) };
    }
}

pub fn detect_windows_system_proxy(target_url: &str) -> Option<String> {
    struct IeProxyConfigGuard(WINHTTP_CURRENT_USER_IE_PROXY_CONFIG);
    impl Drop for IeProxyConfigGuard {
        fn drop(&mut self) {
            free_pwstr_global(self.0.lpszAutoConfigUrl);
            free_pwstr_global(self.0.lpszProxy);
            free_pwstr_global(self.0.lpszProxyBypass);
        }
    }

    struct WinHttpProxyInfoGuard(WINHTTP_PROXY_INFO);
    impl Drop for WinHttpProxyInfoGuard {
        fn drop(&mut self) {
            free_pwstr_global(self.0.lpszProxy);
            free_pwstr_global(self.0.lpszProxyBypass);
        }
    }

    struct WinHttpHandleGuard(*mut core::ffi::c_void);
    impl Drop for WinHttpHandleGuard {
        fn drop(&mut self) {
            if !self.0.is_null() {
                let _ = unsafe { WinHttpCloseHandle(self.0) };
            }
        }
    }

    fn resolve_autoproxy(
        session: *mut core::ffi::c_void,
        target_w: &[u16],
        opts: &mut WINHTTP_AUTOPROXY_OPTIONS,
        is_https_target: bool,
    ) -> Option<String> {
        let mut info = WinHttpProxyInfoGuard(WINHTTP_PROXY_INFO::default());
        if unsafe {
            WinHttpGetProxyForUrl(session, PCWSTR(target_w.as_ptr()), opts, &mut info.0)
        }
        .is_ok()
            && info.0.dwAccessType == WINHTTP_ACCESS_TYPE_NAMED_PROXY
            && !info.0.lpszProxy.is_null()
            && let Ok(raw) = unsafe { info.0.lpszProxy.to_string() }
        {
            return parse_winhttp_proxy_list(&raw, is_https_target);
        }
        None
    }

    let trimmed_target = target_url.trim();
    if trimmed_target.is_empty() {
        return None;
    }
    let is_https_target = trimmed_target
        .get(..8)
        .is_some_and(|p| p.eq_ignore_ascii_case("https://"));

    let mut ie_cfg = IeProxyConfigGuard(WINHTTP_CURRENT_USER_IE_PROXY_CONFIG::default());
    if unsafe { WinHttpGetIEProxyConfigForCurrentUser(&mut ie_cfg.0) }.is_err() {
        return None;
    }

    if ie_cfg.0.fAutoDetect.as_bool() || !ie_cfg.0.lpszAutoConfigUrl.is_null() {
        let session = unsafe {
            WinHttpOpen(
                w!("ZaloRust/1.0"),
                WINHTTP_ACCESS_TYPE_NO_PROXY,
                PCWSTR::null(),
                PCWSTR::null(),
                0,
            )
        };
        if !session.is_null() {
            let _session_guard = WinHttpHandleGuard(session);
            let target_w = to_wide_null(trimmed_target);

            if !ie_cfg.0.lpszAutoConfigUrl.is_null() {
                let mut opts = WINHTTP_AUTOPROXY_OPTIONS {
                    dwFlags: WINHTTP_AUTOPROXY_CONFIG_URL,
                    lpszAutoConfigUrl: PCWSTR(ie_cfg.0.lpszAutoConfigUrl.0),
                    fAutoLogonIfChallenged: TRUE,
                    ..Default::default()
                };
                if let Some(resolved) =
                    resolve_autoproxy(session, &target_w, &mut opts, is_https_target)
                {
                    return Some(resolved);
                }
            }

            if ie_cfg.0.fAutoDetect.as_bool() {
                let mut opts = WINHTTP_AUTOPROXY_OPTIONS {
                    dwFlags: WINHTTP_AUTOPROXY_AUTO_DETECT,
                    dwAutoDetectFlags: WINHTTP_AUTO_DETECT_TYPE_DHCP
                        | WINHTTP_AUTO_DETECT_TYPE_DNS_A,
                    fAutoLogonIfChallenged: TRUE,
                    ..Default::default()
                };
                if let Some(resolved) =
                    resolve_autoproxy(session, &target_w, &mut opts, is_https_target)
                {
                    return Some(resolved);
                }
            }
        }
    }

    if !ie_cfg.0.lpszProxy.is_null()
        && let Ok(raw) = unsafe { ie_cfg.0.lpszProxy.to_string() }
    {
        return parse_winhttp_proxy_list(&raw, is_https_target);
    }

    None
}

fn is_unc_network_path(path: &Path) -> bool {
    let raw = path.to_string_lossy();
    raw.starts_with(r"\\") && !raw.starts_with(r"\\?\")
}

fn system_time_to_unix_ms(time: std::time::SystemTime) -> i64 {
    match time.duration_since(UNIX_EPOCH) {
        Ok(dur) => i64::try_from(dur.as_millis()).unwrap_or(i64::MAX),
        Err(_) => 0,
    }
}

pub fn list_windows_recent_files(limit: usize) -> Vec<RecentOsFile> {
    const MAX_RECENT_FILE_BYTES: u64 = 1_073_741_824;
    if limit == 0 {
        return Vec::new();
    }

    let recent_dir = known_folder_path(&FOLDERID_Recent, "Recent").or_else(|_| {
        std::env::var_os("APPDATA")
            .map(|root| PathBuf::from(root).join("Microsoft\\Windows\\Recent"))
            .ok_or_else(|| anyhow!("Không tìm thấy thư mục Recent"))
    });
    let Ok(recent_dir) = recent_dir else {
        return Vec::new();
    };
    let Ok(entries) = std::fs::read_dir(&recent_dir) else {
        return Vec::new();
    };

    let mut lnk_candidates: Vec<(i64, PathBuf)> = Vec::new();
    for entry in entries.flatten() {
        let path = entry.path();
        let is_lnk = path
            .extension()
            .and_then(|e| e.to_str())
            .is_some_and(|e| e.eq_ignore_ascii_case("lnk"));
        if !is_lnk {
            continue;
        }
        let mtime_ms = entry
            .metadata()
            .and_then(|m| m.modified())
            .map(system_time_to_unix_ms)
            .unwrap_or(0);
        lnk_candidates.push((mtime_ms, path));
    }
    lnk_candidates.sort_by_key(|a| std::cmp::Reverse(a.0));
    let inspect_cap = limit.saturating_mul(8).clamp(128, 512);
    lnk_candidates.truncate(inspect_cap);

    let _com = ToastComGuard::init();
    let Ok(link) =
        (unsafe { CoCreateInstance::<_, IShellLinkW>(&ShellLink, None, CLSCTX_INPROC_SERVER) })
    else {
        return Vec::new();
    };
    let Ok(persist) = link.cast::<IPersistFile>() else {
        return Vec::new();
    };

    let mut seen_paths: HashSet<String> = HashSet::new();
    let mut results: Vec<RecentOsFile> = Vec::new();

    for (_, lnk_path) in lnk_candidates {
        let lnk_str = lnk_path.to_string_lossy();
        let lnk_w = to_wide_null(&lnk_str);
        if unsafe { persist.Load(PCWSTR(lnk_w.as_ptr()), STGM_READ) }.is_err() {
            continue;
        }
        let Some(target_path) = shell_link_idlist_path(&link) else {
            continue;
        };
        if is_unc_network_path(&target_path) {
            continue;
        }
        let Ok(meta) = std::fs::metadata(&target_path) else {
            continue;
        };
        let size_bytes = meta.len();
        if !meta.is_file() || !(1..=MAX_RECENT_FILE_BYTES).contains(&size_bytes) {
            continue;
        }

        let canonical = std::fs::canonicalize(&target_path).unwrap_or_else(|_| target_path.clone());
        let canon_raw = canonical.to_string_lossy();
        let clean_str = canon_raw.strip_prefix(r"\\?\").unwrap_or(&canon_raw);
        let dedup_key = clean_str.to_ascii_lowercase();
        if !seen_paths.insert(dedup_key) {
            continue;
        }

        let clean_path = PathBuf::from(clean_str);
        let name = clean_path
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or_default()
            .to_string();
        if name.is_empty() {
            continue;
        }
        let modified_ms = meta
            .modified()
            .map(system_time_to_unix_ms)
            .unwrap_or(0);

        results.push(RecentOsFile {
            name,
            path: clean_path,
            size_bytes,
            modified_ms,
        });
    }

    results.sort_by(|a, b| {
        b.modified_ms
            .cmp(&a.modified_ms)
            .then_with(|| a.name.cmp(&b.name))
    });
    results.truncate(limit);
    results
}

fn load_embedded_tray_icon() -> HICON {
    if let Some(icon) = try_create_icon_from_ico(EMBEDDED_ICO, 32) {
        return icon;
    }
    unsafe { LoadIconW(None, IDI_APPLICATION) }.unwrap_or_default()
}

fn try_create_icon_from_ico(ico_bytes: &[u8], desired_px: u8) -> Option<HICON> {
    if ico_bytes.len() < 6 {
        return None;
    }
    let reserved = u16::from_le_bytes([ico_bytes[0], ico_bytes[1]]);
    let ico_type = u16::from_le_bytes([ico_bytes[2], ico_bytes[3]]);
    let count = usize::from(u16::from_le_bytes([ico_bytes[4], ico_bytes[5]]));
    if reserved != 0 || ico_type != 1 || count == 0 || ico_bytes.len() < 6 + count * 16 {
        return None;
    }

    let mut best_slice: Option<&[u8]> = None;
    let mut best_score = u32::MAX;
    for idx in 0..count {
        let base = 6 + idx * 16;
        let w = if ico_bytes[base] == 0 {
            256u32
        } else {
            u32::from(ico_bytes[base])
        };
        let h = if ico_bytes[base + 1] == 0 {
            256u32
        } else {
            u32::from(ico_bytes[base + 1])
        };
        let size = u32::from_le_bytes([
            ico_bytes[base + 8],
            ico_bytes[base + 9],
            ico_bytes[base + 10],
            ico_bytes[base + 11],
        ]) as usize;
        let offset = u32::from_le_bytes([
            ico_bytes[base + 12],
            ico_bytes[base + 13],
            ico_bytes[base + 14],
            ico_bytes[base + 15],
        ]) as usize;
        let Some(end) = offset.checked_add(size) else {
            continue;
        };
        if end > ico_bytes.len() || size == 0 {
            continue;
        }
        let target = u32::from(desired_px);
        let diff = w.abs_diff(target) + h.abs_diff(target) + if w < target { 500 } else { 0 };
        if diff < best_score {
            best_score = diff;
            best_slice = Some(&ico_bytes[offset..end]);
        }
    }

    let slice = best_slice?;
    unsafe {
        CreateIconFromResourceEx(
            slice,
            true,
            0x0003_0000,
            i32::from(desired_px),
            i32::from(desired_px),
            LR_DEFAULTCOLOR,
        )
    }
    .ok()
}

fn show_tray_context_menu(tray_hwnd: HWND, shared: &TrayShared) {
    let (sound_muted, auto_start_enabled) = shared
        .state
        .lock()
        .map(|s| (s.sound_muted, s.auto_start_enabled))
        .unwrap_or((false, false));

    unsafe {
        let Ok(menu) = CreatePopupMenu() else {
            return;
        };
        let show_w = to_wide_null(win_tr("Mở Zalo", "Open Zalo"));
        let _ = AppendMenuW(menu, MF_STRING, MENU_ID_SHOW, PCWSTR(show_w.as_ptr()));
        let sound_flags = MF_STRING | if !sound_muted { MF_CHECKED } else { MF_UNCHECKED };
        let sound_w = to_wide_null(win_tr("Âm thanh thông báo", "Notification Sound"));
        let _ = AppendMenuW(
            menu,
            sound_flags,
            MENU_ID_TOGGLE_SOUND,
            PCWSTR(sound_w.as_ptr()),
        );
        let autostart_flags = MF_STRING
            | if auto_start_enabled {
                MF_CHECKED
            } else {
                MF_UNCHECKED
            };
        let autostart_w = to_wide_null(win_tr("Khởi động cùng Windows", "Start with Windows"));
        let _ = AppendMenuW(
            menu,
            autostart_flags,
            MENU_ID_TOGGLE_AUTOSTART,
            PCWSTR(autostart_w.as_ptr()),
        );
        let _ = AppendMenuW(menu, MF_SEPARATOR, 0, PCWSTR::null());
        let quit_w = to_wide_null(win_tr("Thoát", "Exit"));
        let _ = AppendMenuW(menu, MF_STRING, MENU_ID_QUIT, PCWSTR(quit_w.as_ptr()));

        let mut pt = POINT::default();
        if GetCursorPos(&mut pt).is_ok() {
            let _ = SetForegroundWindow(tray_hwnd);
            let flags = TPM_RETURNCMD | TPM_NONOTIFY | TPM_RIGHTBUTTON | TPM_BOTTOMALIGN;
            let selected = TrackPopupMenu(menu, flags, pt.x, pt.y, None, tray_hwnd, None);
            let _ = PostMessageW(Some(tray_hwnd), WM_NULL, WPARAM(0), LPARAM(0));
            match usize::try_from(selected.0).unwrap_or(0) {
                MENU_ID_SHOW => {
                    if let Ok(mut s) = shared.state.lock() {
                        s.events.push_back(TrayEvent::ShowWindow);
                    }
                    request_ui_repaint();
                    set_main_window_visible(true);
                }
                MENU_ID_TOGGLE_SOUND => {
                    if let Ok(mut s) = shared.state.lock() {
                        s.sound_muted = !s.sound_muted;
                        s.events.push_back(TrayEvent::ToggleMuteSound);
                    }
                    request_ui_repaint();
                }
                MENU_ID_TOGGLE_AUTOSTART => {
                    if let Ok(mut s) = shared.state.lock() {
                        s.events.push_back(TrayEvent::ToggleAutoStart);
                    }
                    request_ui_repaint();
                }
                MENU_ID_QUIT => {
                    if let Ok(mut s) = shared.state.lock() {
                        s.events.push_back(TrayEvent::ExitApp);
                    }
                    request_ui_repaint();
                }
                _ => {}
            }
        }
        let _ = DestroyMenu(menu);
    }
}

fn lookup_tray_shared(hwnd: HWND) -> Option<Arc<TrayShared>> {
    tray_instances()
        .lock()
        .ok()
        .and_then(|map| map.get(&(hwnd.0 as isize)).cloned())
}

unsafe extern "system" fn tray_wnd_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    let tb_msg = TASKBAR_CREATED_MSG.load(Ordering::Relaxed);
    if tb_msg != 0 && msg == tb_msg {
        if let Some(shared) = lookup_tray_shared(hwnd) {
            shared.icon_added.store(false, Ordering::Release);
            sync_tray_icon(&shared, false);
            let unread = LAST_TASKBAR_UNREAD.load(Ordering::Acquire);
            if unread > 0 {
                set_taskbar_unread_badge(unread);
            }
        }
        return LRESULT(0);
    }

    match msg {
        WM_TRAY_ICON => {
            let event = (lparam.0 as u32) & 0xFFFF;
            if event == WM_RBUTTONUP || event == WM_CONTEXTMENU {
                if let Some(shared) = lookup_tray_shared(hwnd) {
                    show_tray_context_menu(hwnd, &shared);
                }
                return LRESULT(0);
            }
            if let Some(shared) = lookup_tray_shared(hwnd) {
                let (should_show, emitted) = match shared.state.lock() {
                    Ok(mut state) => {
                        let prev_len = state.events.len();
                        let show = state.handle_callback_event(event);
                        (show, state.events.len() > prev_len)
                    }
                    Err(_) => (false, false),
                };
                if emitted {
                    request_ui_repaint();
                }
                if should_show {
                    set_main_window_visible(true);
                }
            }
            LRESULT(0)
        }
        WM_TRAY_SYNC => {
            if let Some(shared) = lookup_tray_shared(hwnd) {
                sync_tray_icon(&shared, wparam.0 != 0);
            }
            LRESULT(0)
        }
        WM_TRAY_SHOW_WINDOW => {
            if wparam.0 == TRAY_SHOW_MAGIC
                && let Some(shared) = lookup_tray_shared(hwnd)
            {
                if let Ok(mut state) = shared.state.lock() {
                    state.events.push_back(TrayEvent::ShowWindow);
                }
                request_ui_repaint();
                set_main_window_visible(true);
            }
            LRESULT(0)
        }
        WM_COPYDATA => {
            let cds_ptr = lparam.0 as *const COPYDATASTRUCT;
            if !cds_ptr.is_null() {
                let cds = unsafe { &*cds_ptr };
                if cds.dwData == COPYDATA_LAUNCH_ACTIONS_MAGIC
                    && !cds.lpData.is_null()
                    && cds.cbData > 0
                    && cds.cbData <= 64 * 1024
                {
                    let slice = unsafe {
                        std::slice::from_raw_parts(cds.lpData.cast::<u8>(), cds.cbData as usize)
                    };
                    if let Ok(payload) = std::str::from_utf8(slice) {
                        let actions = parse_launch_action_args(payload.lines());
                        if !actions.is_empty() {
                            for action in actions {
                                enqueue_toast_action(action);
                            }
                            if let Some(shared) = lookup_tray_shared(hwnd)
                                && let Ok(mut state) = shared.state.lock()
                            {
                                state.events.push_back(TrayEvent::ShowWindow);
                            }
                            request_ui_repaint();
                            set_main_window_visible(true);
                        }
                    }
                    return LRESULT(1);
                }
            }
            unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
        }
        WM_HOTKEY => {
            if wparam.0 == usize::try_from(HOTKEY_ID_SCREENSHOT).unwrap_or(0)
                && let Some(shared) = lookup_tray_shared(hwnd)
            {
                if let Ok(mut state) = shared.state.lock() {
                    state.pending_screenshot_hotkey = true;
                }
                request_ui_repaint();
            } else if wparam.0 == usize::try_from(HOTKEY_ID_TOGGLE_WINDOW).unwrap_or(0)
                && let Some(shared) = lookup_tray_shared(hwnd)
            {
                if let Ok(mut state) = shared.state.lock() {
                    state.pending_toggle_window_hotkey = true;
                }
                request_ui_repaint();
            }
            LRESULT(0)
        }
        WM_TRAY_UPDATE_HOTKEY => {
            let ok = if let Some(shared) = lookup_tray_shared(hwnd) {
                let mods = u32::try_from(wparam.0).unwrap_or(0);
                let vk = u32::try_from(lparam.0).unwrap_or(0);
                apply_hotkey_registration(
                    hwnd,
                    HOTKEY_ID_SCREENSHOT,
                    &shared.hotkey_registered,
                    mods,
                    vk,
                )
            } else {
                false
            };
            LRESULT(if ok { 1 } else { 0 })
        }
        WM_TRAY_UPDATE_TOGGLE_HOTKEY => {
            let ok = if let Some(shared) = lookup_tray_shared(hwnd) {
                let mods = u32::try_from(wparam.0).unwrap_or(0);
                let vk = u32::try_from(lparam.0).unwrap_or(0);
                apply_hotkey_registration(
                    hwnd,
                    HOTKEY_ID_TOGGLE_WINDOW,
                    &shared.toggle_hotkey_registered,
                    mods,
                    vk,
                )
            } else {
                false
            };
            LRESULT(if ok { 1 } else { 0 })
        }
        WM_POWERBROADCAST => {
            if wparam.0 == PBT_APMRESUMEAUTOMATIC || wparam.0 == PBT_APMRESUMESUSPEND {
                POWER_RESUMED_FLAG.store(true, Ordering::Release);
                request_ui_repaint();
            } else if wparam.0 == PBT_APMSUSPEND {
                OS_SESSION_LOCKED_PENDING.store(true, Ordering::Release);
                request_ui_repaint();
            }
            LRESULT(1)
        }
        WM_WTSSESSION_CHANGE => {
            if wparam.0 == WTS_SESSION_LOCK {
                OS_SESSION_LOCKED_PENDING.store(true, Ordering::Release);
                request_ui_repaint();
            }
            LRESULT(0)
        }
        WM_CLOSE => {
            let _ = unsafe { DestroyWindow(hwnd) };
            LRESULT(0)
        }
        WM_DESTROY => {
            if let Ok(mut map) = tray_instances().lock()
                && let Some(shared) = map.remove(&(hwnd.0 as isize))
            {
                if shared.hotkey_registered.swap(false, Ordering::AcqRel) {
                    let _ = unsafe { UnregisterHotKey(Some(hwnd), HOTKEY_ID_SCREENSHOT) };
                }
                if shared.toggle_hotkey_registered.swap(false, Ordering::AcqRel) {
                    let _ = unsafe { UnregisterHotKey(Some(hwnd), HOTKEY_ID_TOGGLE_WINDOW) };
                }
                if shared
                    .session_notification_registered
                    .swap(false, Ordering::AcqRel)
                {
                    unregister_wts_session_notification(hwnd);
                }
                shared.hwnd.store(0, Ordering::Release);
            }
            unsafe { PostQuitMessage(0) };
            LRESULT(0)
        }
        _ => unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) },
    }
}

fn copy_wide_trunc(dst: &mut [u16], src: &str) {
    dst.fill(0);
    let max_chars = dst.len().saturating_sub(1);
    for (idx, code_unit) in src.encode_utf16().take(max_chars).enumerate() {
        dst[idx] = code_unit;
    }
}

pub fn read_clipboard_image_png() -> Option<(String, Vec<u8>)> {
    if let Some(_clip_guard) = open_clipboard_with_retry()
        && let Some(png_bytes) = read_clipboard_dib_or_png_bytes()
    {
        let filename = format!("clipboard_{}.png", chrono::Utc::now().timestamp_millis());
        return Some((filename, png_bytes));
    }

    let mut clipboard = arboard::Clipboard::new().ok()?;
    let img = clipboard.get_image().ok()?;
    let w = u32::try_from(img.width).ok()?;
    let h = u32::try_from(img.height).ok()?;
    let rgba = RgbaImage::from_raw(w, h, img.bytes.into_owned())?;
    let mut png_bytes = Vec::new();
    let mut cursor = Cursor::new(&mut png_bytes);
    rgba.write_to(&mut cursor, ImageFormat::Png).ok()?;
    let filename = format!("clipboard_{}.png", chrono::Utc::now().timestamp_millis());
    Some((filename, png_bytes))
}

fn normalize_clipboard_newlines(s: String) -> String {
    if s.contains('\r') {
        s.replace("\r\n", "\n").replace('\r', "\n")
    } else {
        s
    }
}

pub fn read_clipboard_plain_text() -> Option<String> {
    let _clip_guard = open_clipboard_with_retry()?;
    let bytes = read_clipboard_global_bytes(u32::from(CF_UNICODETEXT.0))?;
    let text = normalize_clipboard_newlines(bytes_to_nul_terminated_utf16(&bytes));
    (!text.is_empty()).then_some(text)
}

pub fn read_clipboard_text() -> Option<String> {
    if let Ok(mut clipboard) = arboard::Clipboard::new()
        && let Ok(text) = clipboard.get_text()
        && !text.is_empty()
    {
        return Some(normalize_clipboard_newlines(text));
    }

    let _clip_guard = open_clipboard_with_retry()?;

    if let Some(bytes) = read_clipboard_global_bytes(u32::from(CF_UNICODETEXT.0)) {
        let text = normalize_clipboard_newlines(bytes_to_nul_terminated_utf16(&bytes));
        if !text.is_empty() {
            return Some(text);
        }
    }
    if let Some(fmt) = cf_rtf_clipboard_format()
        && let Some(bytes) = read_clipboard_global_bytes(fmt)
    {
        let raw = bytes_to_nul_terminated_utf8(&bytes);
        let decoded = decode_rtf_plain_text(&raw);
        if !decoded.trim().is_empty() {
            return Some(normalize_clipboard_newlines(decoded));
        }
    }
    if let Some(fmt) = cf_html_clipboard_format()
        && let Some(bytes) = read_clipboard_global_bytes(fmt)
    {
        let raw = bytes_to_nul_terminated_utf8(&bytes);
        if let Some((text, _)) = parse_cf_html_to_rich_text(&raw) {
            return Some(normalize_clipboard_newlines(text));
        }
    }
    None
}

fn filter_clipboard_file_paths(paths: impl IntoIterator<Item = PathBuf>) -> Vec<PathBuf> {
    paths
        .into_iter()
        .filter(|p| !p.as_os_str().is_empty() && p.is_file())
        .collect()
}

fn filter_clipboard_paths_with_dirs(paths: impl IntoIterator<Item = PathBuf>) -> Vec<PathBuf> {
    paths
        .into_iter()
        .filter(|p| !p.as_os_str().is_empty() && (p.is_file() || p.is_dir()))
        .collect()
}

struct ClipboardGuard;
impl Drop for ClipboardGuard {
    fn drop(&mut self) {
        let _ = unsafe { CloseClipboard() };
    }
}

fn open_clipboard_with_retry_for(hwnd: Option<HWND>) -> Option<ClipboardGuard> {
    for attempt in 0..6 {
        if unsafe { OpenClipboard(hwnd) }.is_ok() {
            return Some(ClipboardGuard);
        }
        if attempt < 5 {
            std::thread::sleep(Duration::from_millis(15));
        }
    }
    None
}

fn open_clipboard_with_retry() -> Option<ClipboardGuard> {
    open_clipboard_with_retry_for(None)
}

fn read_clipboard_hdrop_paths() -> Vec<PathBuf> {
    let Some(_guard) = open_clipboard_with_retry() else {
        return Vec::new();
    };

    let Ok(handle) = (unsafe { GetClipboardData(u32::from(CF_HDROP.0)) }) else {
        return Vec::new();
    };
    if handle.is_invalid() {
        return Vec::new();
    }

    let hdrop = HDROP(handle.0);
    let count = unsafe { DragQueryFileW(hdrop, u32::MAX, None) };
    if count == 0 || count == u32::MAX {
        return Vec::new();
    }

    let mut raw_paths = Vec::with_capacity(usize::try_from(count).unwrap_or(0).min(256));
    for idx in 0..count {
        let len = unsafe { DragQueryFileW(hdrop, idx, None) };
        if len == 0 {
            continue;
        }
        let buf_len = usize::try_from(len).unwrap_or(0).saturating_add(1);
        let mut buf = vec![0u16; buf_len];
        let copied = unsafe { DragQueryFileW(hdrop, idx, Some(&mut buf)) };
        if copied > 0 {
            let os = OsString::from_wide(&buf[..usize::try_from(copied).unwrap_or(0)]);
            raw_paths.push(PathBuf::from(os));
        }
    }
    raw_paths
}

pub fn read_clipboard_file_paths() -> Vec<PathBuf> {
    filter_clipboard_file_paths(read_clipboard_hdrop_paths())
}

pub fn read_clipboard_paths_with_dirs() -> Vec<PathBuf> {
    filter_clipboard_paths_with_dirs(read_clipboard_hdrop_paths())
}

fn cf_html_clipboard_format() -> Option<u32> {
    if let Some(&id) = CF_HTML_FORMAT_ID.get() {
        return Some(id);
    }
    let id = unsafe { RegisterClipboardFormatW(w!("HTML Format")) };
    if id == 0 {
        return None;
    }
    let _ = CF_HTML_FORMAT_ID.set(id);
    Some(id)
}

fn cf_png_clipboard_format() -> Option<u32> {
    if let Some(&id) = CF_PNG_FORMAT_ID.get() {
        return Some(id);
    }
    let id = unsafe { RegisterClipboardFormatW(w!("PNG")) };
    if id == 0 {
        return None;
    }
    let _ = CF_PNG_FORMAT_ID.set(id);
    Some(id)
}

fn cf_image_png_clipboard_format() -> Option<u32> {
    if let Some(&id) = CF_IMAGE_PNG_FORMAT_ID.get() {
        return Some(id);
    }
    let id = unsafe { RegisterClipboardFormatW(w!("image/png")) };
    if id == 0 {
        return None;
    }
    let _ = CF_IMAGE_PNG_FORMAT_ID.set(id);
    Some(id)
}

fn cf_rtf_clipboard_format() -> Option<u32> {
    if let Some(&id) = CF_RTF_FORMAT_ID.get() {
        return Some(id);
    }
    let id = unsafe { RegisterClipboardFormatW(w!("Rich Text Format")) };
    if id == 0 {
        return None;
    }
    let _ = CF_RTF_FORMAT_ID.set(id);
    Some(id)
}

fn cf_preferred_dropeffect_format() -> Option<u32> {
    if let Some(&id) = CF_PREFERRED_DROPEFFECT_ID.get() {
        return Some(id);
    }
    let id = unsafe { RegisterClipboardFormatW(w!("Preferred DropEffect")) };
    if id == 0 {
        return None;
    }
    let _ = CF_PREFERRED_DROPEFFECT_ID.set(id);
    Some(id)
}

pub(crate) fn trim_png_to_iend(bytes: &[u8]) -> Option<Vec<u8>> {
    const PNG_SIGNATURE: &[u8; 8] = b"\x89PNG\r\n\x1a\n";
    if !bytes.starts_with(PNG_SIGNATURE) {
        return None;
    }
    let mut pos = PNG_SIGNATURE.len();
    while bytes.len().saturating_sub(pos) >= 8 {
        let chunk_len =
            u32::from_be_bytes([bytes[pos], bytes[pos + 1], bytes[pos + 2], bytes[pos + 3]]);
        let chunk_type = [
            bytes[pos + 4],
            bytes[pos + 5],
            bytes[pos + 6],
            bytes[pos + 7],
        ];
        if pos == 8 && chunk_type != *b"IHDR" {
            return None;
        }
        let next = pos.checked_add(12)?.checked_add(chunk_len as usize)?;
        if next > bytes.len() {
            return None;
        }
        if chunk_type == *b"IEND" && chunk_len == 0 {
            return Some(bytes[..next].to_vec());
        }
        pos = next;
    }
    None
}

fn read_clipboard_dib_or_png_bytes() -> Option<Vec<u8>> {
    for fmt in [cf_png_clipboard_format(), cf_image_png_clipboard_format()]
        .into_iter()
        .flatten()
    {
        if let Some(png) =
            read_clipboard_global_bytes(fmt).and_then(|bytes| trim_png_to_iend(&bytes))
        {
            return Some(png);
        }
    }
    if let Some(dibv5) =
        read_clipboard_global_bytes(u32::from(CF_DIBV5.0)).and_then(|dib| dib_bytes_to_png(&dib))
    {
        return Some(dibv5);
    }
    read_clipboard_global_bytes(u32::from(CF_DIB.0)).and_then(|dib| dib_bytes_to_png(&dib))
}

fn read_clipboard_global_bytes(format_id: u32) -> Option<Vec<u8>> {
    struct GlobalUnlockGuard(HGLOBAL);
    impl Drop for GlobalUnlockGuard {
        fn drop(&mut self) {
            let _ = unsafe { GlobalUnlock(self.0) };
        }
    }

    let handle = unsafe { GetClipboardData(format_id) }.ok()?;
    if handle.is_invalid() {
        return None;
    }
    let hglobal = HGLOBAL(handle.0);
    let ptr = unsafe { GlobalLock(hglobal) }.cast::<u8>();
    if ptr.is_null() {
        return None;
    }
    let _lock_guard = GlobalUnlockGuard(hglobal);

    let size = unsafe { GlobalSize(hglobal) };
    if size == 0 {
        return None;
    }
    let slice = unsafe { std::slice::from_raw_parts(ptr, size) };
    Some(slice.to_vec())
}

fn bytes_to_nul_terminated_utf8(bytes: &[u8]) -> String {
    let nul_len = bytes.iter().position(|&b| b == 0).unwrap_or(bytes.len());
    String::from_utf8_lossy(&bytes[..nul_len]).into_owned()
}

fn bytes_to_nul_terminated_utf16(bytes: &[u8]) -> String {
    let words: Vec<u16> = bytes
        .as_chunks::<2>()
        .0
        .iter()
        .map(|c| u16::from_le_bytes(*c))
        .take_while(|&ch| ch != 0)
        .collect();
    String::from_utf16_lossy(&words)
}

fn extract_masked_channel(word: u32, mask: u32) -> u8 {
    if mask == 0 {
        return 0;
    }
    let shift = mask.trailing_zeros();
    let bits = (mask >> shift).count_ones();
    let val = (word & mask) >> shift;
    if bits == 8 {
        val as u8
    } else if bits == 0 {
        0
    } else {
        let max_val = (1u32 << bits) - 1;
        ((val * 255 + max_val / 2) / max_val).min(255) as u8
    }
}

pub(crate) fn dib_bytes_to_png(dib: &[u8]) -> Option<Vec<u8>> {
    if dib.len() < 12 {
        return None;
    }
    let header_size = u32::from_le_bytes([dib[0], dib[1], dib[2], dib[3]]) as usize;
    if (header_size != 12 && header_size < 40) || header_size > dib.len() {
        return None;
    }

    if header_size >= 40 {
        let width_i32 = i32::from_le_bytes([dib[4], dib[5], dib[6], dib[7]]);
        let height_i32 = i32::from_le_bytes([dib[8], dib[9], dib[10], dib[11]]);
        let planes = u16::from_le_bytes([dib[12], dib[13]]);
        let bit_count = u16::from_le_bytes([dib[14], dib[15]]);
        let compression = u32::from_le_bytes([dib[16], dib[17], dib[18], dib[19]]);
        let clr_used = u32::from_le_bytes([dib[32], dib[33], dib[34], dib[35]]);

        if width_i32 > 0
            && height_i32 != 0
            && planes == 1
            && bit_count == 32
            && (compression == 0 || compression == 3)
        {
            let masks_opt = if compression == 3 {
                if header_size >= 56 {
                    Some((
                        u32::from_le_bytes([dib[40], dib[41], dib[42], dib[43]]),
                        u32::from_le_bytes([dib[44], dib[45], dib[46], dib[47]]),
                        u32::from_le_bytes([dib[48], dib[49], dib[50], dib[51]]),
                        u32::from_le_bytes([dib[52], dib[53], dib[54], dib[55]]),
                        0usize,
                    ))
                } else if header_size == 40 && dib.len() >= 52 {
                    Some((
                        u32::from_le_bytes([dib[40], dib[41], dib[42], dib[43]]),
                        u32::from_le_bytes([dib[44], dib[45], dib[46], dib[47]]),
                        u32::from_le_bytes([dib[48], dib[49], dib[50], dib[51]]),
                        0u32,
                        12usize,
                    ))
                } else {
                    None
                }
            } else {
                let a_mask = if header_size >= 108 { 0xFF00_0000 } else { 0 };
                Some((0x00FF_0000, 0x0000_FF00, 0x0000_00FF, a_mask, 0usize))
            };

            if let Some((r_mask, g_mask, b_mask, a_mask, mask_bytes)) = masks_opt {
                let width = u32::try_from(width_i32).ok()?;
                let height = height_i32.unsigned_abs();
                let top_down = height_i32 < 0;
                let w_usize = usize::try_from(width).ok()?;
                let h_usize = usize::try_from(height).ok()?;
                let pixel_bytes = w_usize.checked_mul(h_usize)?.checked_mul(4)?;
                let palette_bytes = usize::try_from(clr_used).ok()?.checked_mul(4)?;
                let pixel_offset = header_size
                    .checked_add(mask_bytes)?
                    .checked_add(palette_bytes)?;
                if let Some(end) = pixel_offset.checked_add(pixel_bytes)
                    && dib.len() >= end
                {
                    let src = &dib[pixel_offset..end];
                    let ignore_alpha =
                        (compression == 3 && a_mask == 0) || (header_size < 108 && compression == 0);
                    let mut has_nonzero_alpha = false;
                    let mut rgba = vec![0u8; pixel_bytes];
                    for y in 0..h_usize {
                        let src_y = if top_down { y } else { h_usize - 1 - y };
                        for x in 0..w_usize {
                            let s_idx = (src_y * w_usize + x) * 4;
                            let d_idx = (y * w_usize + x) * 4;
                            let word = u32::from_le_bytes([
                                src[s_idx],
                                src[s_idx + 1],
                                src[s_idx + 2],
                                src[s_idx + 3],
                            ]);
                            let a = if ignore_alpha {
                                255
                            } else if a_mask != 0 {
                                extract_masked_channel(word, a_mask)
                            } else {
                                ((word >> 24) & 0xFF) as u8
                            };
                            if a != 0 {
                                has_nonzero_alpha = true;
                            }
                            rgba[d_idx] = extract_masked_channel(word, r_mask);
                            rgba[d_idx + 1] = extract_masked_channel(word, g_mask);
                            rgba[d_idx + 2] = extract_masked_channel(word, b_mask);
                            rgba[d_idx + 3] = a;
                        }
                    }
                    if !has_nonzero_alpha {
                        for px in rgba.as_chunks_mut::<4>().0 {
                            px[3] = 255;
                        }
                    }
                    let img = RgbaImage::from_raw(width, height, rgba)?;
                    let mut png_bytes = Vec::new();
                    let mut cursor = Cursor::new(&mut png_bytes);
                    img.write_to(&mut cursor, ImageFormat::Png).ok()?;
                    return Some(png_bytes);
                }
            }
        }
    }

    let palette_and_mask_bytes = if header_size >= 40 {
        let bit_count = u16::from_le_bytes([dib[14], dib[15]]);
        let compression = u32::from_le_bytes([dib[16], dib[17], dib[18], dib[19]]);
        let clr_used = u32::from_le_bytes([dib[32], dib[33], dib[34], dib[35]]);
        let palette_bytes = if clr_used > 0 {
            usize::try_from(clr_used).ok()?.checked_mul(4)?
        } else if bit_count <= 8 {
            (1usize << bit_count).checked_mul(4)?
        } else {
            0
        };
        let mask_bytes = if header_size == 40 && compression == 3 {
            12usize
        } else {
            0usize
        };
        mask_bytes.checked_add(palette_bytes)?
    } else {
        let bit_count = u16::from_le_bytes([dib[10], dib[11]]);
        if bit_count <= 8 {
            (1usize << bit_count).checked_mul(3)?
        } else {
            0
        }
    };

    let bf_off_bits = 14usize
        .checked_add(header_size)?
        .checked_add(palette_and_mask_bytes)?;
    let total_size = 14usize.checked_add(dib.len())?;

    let mut bmp = Vec::with_capacity(total_size);
    bmp.extend_from_slice(b"BM");
    bmp.extend_from_slice(&u32::try_from(total_size).ok()?.to_le_bytes());
    bmp.extend_from_slice(&0u32.to_le_bytes());
    bmp.extend_from_slice(&u32::try_from(bf_off_bits).ok()?.to_le_bytes());
    bmp.extend_from_slice(dib);

    let img = image::load_from_memory_with_format(&bmp, ImageFormat::Bmp).ok()?;
    let mut png_bytes = Vec::new();
    let mut cursor = Cursor::new(&mut png_bytes);
    img.write_to(&mut cursor, ImageFormat::Png).ok()?;
    Some(png_bytes)
}

pub fn read_clipboard_rich_text() -> Option<(String, Vec<OutgoingStyle>)> {
    let _clip_guard = open_clipboard_with_retry()?;

    if let Some(fmt) = cf_html_clipboard_format()
        && let Some(bytes) = read_clipboard_global_bytes(fmt)
    {
        let raw = bytes_to_nul_terminated_utf8(&bytes);
        if let Some(rich) = parse_cf_html_to_rich_text(&raw) {
            return Some(rich);
        }
    }

    if let Some(fmt) = cf_rtf_clipboard_format()
        && let Some(bytes) = read_clipboard_global_bytes(fmt)
    {
        let raw = bytes_to_nul_terminated_utf8(&bytes);
        let text = decode_rtf_plain_text(&raw);
        if !text.trim().is_empty() {
            return Some((text, Vec::new()));
        }
    }

    None
}

struct ClipboardOwnerWindowGuard(Option<HWND>);

impl Drop for ClipboardOwnerWindowGuard {
    fn drop(&mut self) {
        if let Some(hwnd) = self.0.take() {
            let _ = unsafe { DestroyWindow(hwnd) };
        }
    }
}

fn open_clipboard_for_write() -> Option<(ClipboardGuard, ClipboardOwnerWindowGuard)> {
    let existing = find_main_app_hwnd().or_else(|| {
        global_tray_slot()
            .lock()
            .ok()
            .and_then(|slot| slot.as_ref().and_then(|c| c.shared.current_hwnd()))
    });

    let (owner_hwnd, owned_window) = match existing {
        Some(hwnd) => (hwnd, ClipboardOwnerWindowGuard(None)),
        None => {
            let hinstance: windows::Win32::Foundation::HINSTANCE =
                unsafe { GetModuleHandleW(None) }
                    .map(Into::into)
                    .unwrap_or_default();
            let hwnd = unsafe {
                CreateWindowExW(
                    WINDOW_EX_STYLE::default(),
                    w!("STATIC"),
                    PCWSTR::null(),
                    WS_OVERLAPPED,
                    0,
                    0,
                    0,
                    0,
                    Some(HWND_MESSAGE),
                    None,
                    Some(hinstance),
                    None,
                )
            }
            .ok()?;
            (hwnd, ClipboardOwnerWindowGuard(Some(hwnd)))
        }
    };

    let guard = open_clipboard_with_retry_for(Some(owner_hwnd))?;
    Some((guard, owned_window))
}

fn set_clipboard_global_bytes(format_id: u32, bytes: &[u8]) -> bool {
    let Ok(hglobal) = (unsafe { GlobalAlloc(GMEM_MOVEABLE, bytes.len()) }) else {
        return false;
    };
    let ptr = unsafe { GlobalLock(hglobal) }.cast::<u8>();
    if ptr.is_null() {
        let _ = unsafe { GlobalFree(Some(hglobal)) };
        return false;
    }
    unsafe {
        std::ptr::copy_nonoverlapping(bytes.as_ptr(), ptr, bytes.len());
    }
    let _ = unsafe { GlobalUnlock(hglobal) };

    if unsafe { SetClipboardData(format_id, Some(HANDLE(hglobal.0))) }.is_err() {
        let _ = unsafe { GlobalFree(Some(hglobal)) };
        return false;
    }
    true
}

fn write_clipboard_unicode_text_open(plain_text: &str) -> bool {
    let wide = to_wide_null(plain_text);
    let bytes = unsafe {
        std::slice::from_raw_parts(
            wide.as_ptr().cast::<u8>(),
            wide.len() * std::mem::size_of::<u16>(),
        )
    };
    set_clipboard_global_bytes(u32::from(CF_UNICODETEXT.0), bytes)
}

fn write_clipboard_text(plain_text: &str) -> bool {
    let Some((_clip_guard, _owner_guard)) = open_clipboard_for_write() else {
        return false;
    };
    if unsafe { EmptyClipboard() }.is_err() {
        return false;
    }
    write_clipboard_unicode_text_open(plain_text)
}

pub fn write_clipboard_rich_html(plain_text: &str, html_fragment: &str) -> bool {
    if html_fragment.trim().is_empty() {
        return write_clipboard_text(plain_text);
    }
    let Some((_clip_guard, _owner_guard)) = open_clipboard_for_write() else {
        return false;
    };
    if unsafe { EmptyClipboard() }.is_err() {
        return false;
    }

    let wrote_text = write_clipboard_unicode_text_open(plain_text);

    let mut wrote_html = false;
    if let Some(html_fmt) = cf_html_clipboard_format() {
        let mut html_bytes = build_cf_html_clipboard_payload(html_fragment);
        html_bytes.push(0);
        wrote_html = set_clipboard_global_bytes(html_fmt, &html_bytes);
    }

    if let Some(rtf_fmt) = cf_rtf_clipboard_format() {
        let mut rtf_bytes = build_rtf_from_plain_text(plain_text);
        rtf_bytes.push(0);
        let _ = set_clipboard_global_bytes(rtf_fmt, &rtf_bytes);
    }

    wrote_text && wrote_html
}

pub(crate) fn build_hdrop_bytes(paths: &[&Path]) -> Vec<u8> {
    use std::os::windows::ffi::OsStrExt;

    let header = DROPFILES {
        pFiles: std::mem::size_of::<DROPFILES>() as u32,
        pt: POINT { x: 0, y: 0 },
        fNC: BOOL(0),
        fWide: TRUE,
    };
    let mut out = Vec::with_capacity(std::mem::size_of::<DROPFILES>() + paths.len() * 64 + 2);
    let header_bytes = unsafe {
        std::slice::from_raw_parts(
            (&header as *const DROPFILES).cast::<u8>(),
            std::mem::size_of::<DROPFILES>(),
        )
    };
    out.extend_from_slice(header_bytes);

    for path in paths {
        if path.as_os_str().is_empty() {
            continue;
        }
        for unit in path.as_os_str().encode_wide() {
            out.extend_from_slice(&unit.to_le_bytes());
        }
        out.extend_from_slice(&0u16.to_le_bytes());
    }
    out.extend_from_slice(&0u16.to_le_bytes());
    out
}

pub fn write_clipboard_file_paths(paths: &[PathBuf]) -> Result<()> {
    let mut normalized: Vec<PathBuf> = Vec::with_capacity(paths.len());
    let mut seen = HashSet::new();
    for path in paths {
        if path.as_os_str().is_empty() {
            continue;
        }
        let resolved = match std::fs::canonicalize(path) {
            Ok(canon) => {
                let raw = canon.to_string_lossy();
                if let Some(unc) = raw.strip_prefix(r"\\?\UNC\") {
                    PathBuf::from(format!(r"\\{unc}"))
                } else if let Some(local) = raw.strip_prefix(r"\\?\") {
                    PathBuf::from(local)
                } else {
                    canon
                }
            }
            Err(_) => path.clone(),
        };
        if resolved.as_os_str().is_empty() {
            continue;
        }
        let key = resolved.to_string_lossy().to_ascii_lowercase();
        if seen.insert(key) {
            normalized.push(resolved);
        }
    }
    if normalized.is_empty() {
        return Err(anyhow!("Không có đường dẫn tệp hợp lệ để sao chép."));
    }

    let path_refs: Vec<&Path> = normalized.iter().map(PathBuf::as_path).collect();
    let hdrop_bytes = build_hdrop_bytes(&path_refs);

    let (_clip_guard, _owner_guard) = open_clipboard_for_write()
        .ok_or_else(|| anyhow!("Không mở được clipboard Windows."))?;
    unsafe { EmptyClipboard() }.context("Xóa clipboard trước khi ghi tệp thất bại")?;

    if !set_clipboard_global_bytes(u32::from(CF_HDROP.0), &hdrop_bytes) {
        return Err(anyhow!("Ghi CF_HDROP vào clipboard thất bại."));
    }
    if let Some(drop_effect_fmt) = cf_preferred_dropeffect_format() {
        let effect_bytes = DROPEFFECT_COPY.0.to_le_bytes();
        if !set_clipboard_global_bytes(drop_effect_fmt, &effect_bytes) {
            return Err(anyhow!("Ghi Preferred DropEffect vào clipboard thất bại."));
        }
    }
    Ok(())
}

pub fn write_clipboard_image_rgba(
    width: usize,
    height: usize,
    rgba: &[u8],
    png_bytes: Option<&[u8]>,
) -> Result<()> {
    const LCS_SRGB: u32 = 0x7352_4742;

    if width == 0 || height == 0 {
        return Err(anyhow!("Kích thước ảnh clipboard không hợp lệ."));
    }
    let expected_len = width
        .checked_mul(height)
        .and_then(|px| px.checked_mul(4))
        .ok_or_else(|| anyhow!("Kích thước ảnh clipboard bị tràn số."))?;
    if rgba.len() != expected_len {
        return Err(anyhow!(
            "Dữ liệu RGBA không khớp kích thước ({} != {}).",
            rgba.len(),
            expected_len
        ));
    }

    let width_u32 = u32::try_from(width).context("Chiều rộng ảnh vượt quá u32")?;
    let height_u32 = u32::try_from(height).context("Chiều cao ảnh vượt quá u32")?;
    let width_i32 = i32::try_from(width).context("Chiều rộng ảnh vượt quá i32")?;
    let height_i32 = i32::try_from(height).context("Chiều cao ảnh vượt quá i32")?;
    let image_size_u32 = u32::try_from(expected_len).context("Dung lượng pixel vượt quá u32")?;

    let owned_png: Vec<u8>;
    let png_slice: &[u8] = match png_bytes {
        Some(bytes) if !bytes.is_empty() => bytes,
        _ => {
            let mut buf = Vec::new();
            image::codecs::png::PngEncoder::new(&mut buf)
                .write_image(rgba, width_u32, height_u32, ExtendedColorType::Rgba8)
                .context("Mã hóa PNG cho clipboard thất bại")?;
            owned_png = buf;
            &owned_png
        }
    };

    let v5_size = std::mem::size_of::<BITMAPV5HEADER>();
    let mut dibv5_bytes = Vec::with_capacity(v5_size + expected_len);
    let v5_header = BITMAPV5HEADER {
        bV5Size: v5_size as u32,
        bV5Width: width_i32,
        bV5Height: height_i32,
        bV5Planes: 1,
        bV5BitCount: 32,
        bV5Compression: BI_BITFIELDS,
        bV5SizeImage: image_size_u32,
        bV5RedMask: 0x00FF_0000,
        bV5GreenMask: 0x0000_FF00,
        bV5BlueMask: 0x0000_00FF,
        bV5AlphaMask: 0xFF00_0000,
        bV5CSType: LCS_SRGB,
        ..Default::default()
    };
    let v5_header_bytes = unsafe {
        std::slice::from_raw_parts((&v5_header as *const BITMAPV5HEADER).cast::<u8>(), v5_size)
    };
    dibv5_bytes.extend_from_slice(v5_header_bytes);

    let info_size = std::mem::size_of::<BITMAPINFOHEADER>();
    let mut dib_bytes = Vec::with_capacity(info_size + expected_len);
    let info_header = BITMAPINFOHEADER {
        biSize: info_size as u32,
        biWidth: width_i32,
        biHeight: height_i32,
        biPlanes: 1,
        biBitCount: 32,
        biCompression: BI_RGB.0,
        biSizeImage: image_size_u32,
        ..Default::default()
    };
    let info_header_bytes = unsafe {
        std::slice::from_raw_parts(
            (&info_header as *const BITMAPINFOHEADER).cast::<u8>(),
            info_size,
        )
    };
    dib_bytes.extend_from_slice(info_header_bytes);

    for dst_y in 0..height {
        let src_y = height - 1 - dst_y;
        let row_start = src_y * width * 4;
        for x in 0..width {
            let idx = row_start + x * 4;
            let r = rgba[idx];
            let g = rgba[idx + 1];
            let b = rgba[idx + 2];
            let a = rgba[idx + 3];
            dibv5_bytes.extend_from_slice(&[b, g, r, a]);

            let alpha = u16::from(a);
            let inv_alpha = 255 - alpha;
            let comp_r = ((u16::from(r) * alpha + 255 * inv_alpha + 127) / 255) as u8;
            let comp_g = ((u16::from(g) * alpha + 255 * inv_alpha + 127) / 255) as u8;
            let comp_b = ((u16::from(b) * alpha + 255 * inv_alpha + 127) / 255) as u8;
            dib_bytes.extend_from_slice(&[comp_b, comp_g, comp_r, 255]);
        }
    }

    let (_clip_guard, _owner_guard) = open_clipboard_for_write()
        .ok_or_else(|| anyhow!("Không mở được clipboard Windows."))?;
    unsafe { EmptyClipboard() }.context("Xóa clipboard trước khi ghi ảnh thất bại")?;

    let mut wrote_any = false;
    if let Some(png_fmt) = cf_png_clipboard_format() {
        wrote_any |= set_clipboard_global_bytes(png_fmt, png_slice);
    }
    wrote_any |= set_clipboard_global_bytes(u32::from(CF_DIBV5.0), &dibv5_bytes);
    wrote_any |= set_clipboard_global_bytes(u32::from(CF_DIB.0), &dib_bytes);
    if !wrote_any {
        return Err(anyhow!("Không ghi được dữ liệu ảnh vào clipboard."));
    }
    Ok(())
}

pub fn read_clipboard_excel_payload() -> Option<ClipboardExcelPayload> {
    let _clip_guard = open_clipboard_with_retry()?;

    let plain_text = read_clipboard_global_bytes(u32::from(CF_UNICODETEXT.0))
        .map(|b| bytes_to_nul_terminated_utf16(&b))
        .unwrap_or_default();
    let cf_html = cf_html_clipboard_format()
        .and_then(read_clipboard_global_bytes)
        .map(|b| bytes_to_nul_terminated_utf8(&b));

    if !looks_like_tabular_clipboard_text(&plain_text, cf_html.as_deref()) {
        return None;
    }

    let png_bytes = read_clipboard_dib_or_png_bytes()?;

    let text = if !plain_text.trim().is_empty() {
        plain_text
    } else if let Some(html) = cf_html.as_deref() {
        parse_cf_html_to_rich_text(html)
            .map(|(t, _)| t)
            .unwrap_or_default()
    } else {
        String::new()
    };
    if text.trim().is_empty() || png_bytes.is_empty() {
        return None;
    }

    Some(ClipboardExcelPayload { text, png_bytes })
}

#[windows_core::implement(IDropSource)]
struct FileDropSource;

impl IDropSource_Impl for FileDropSource_Impl {
    fn QueryContinueDrag(
        &self,
        fescapepressed: BOOL,
        grfkeystate: MODIFIERKEYS_FLAGS,
    ) -> windows_core::HRESULT {
        if fescapepressed.as_bool() {
            DRAGDROP_S_CANCEL
        } else if (grfkeystate.0 & MK_LBUTTON.0) == 0 {
            DRAGDROP_S_DROP
        } else {
            S_OK
        }
    }

    fn GiveFeedback(&self, _dweffect: DROPEFFECT) -> windows_core::HRESULT {
        DRAGDROP_S_USEDEFAULTCURSORS
    }
}

struct OleInitGuard(bool);

impl Drop for OleInitGuard {
    fn drop(&mut self) {
        if self.0 {
            unsafe { OleUninitialize() };
        }
    }
}

struct PidlGuard(*mut ITEMIDLIST);

impl Drop for PidlGuard {
    fn drop(&mut self) {
        if !self.0.is_null() {
            unsafe { ILFree(Some(self.0)) };
        }
    }
}

pub fn start_file_drag_out(paths: &[PathBuf]) -> DragOutOutcome {
    let mut clean_paths: Vec<PathBuf> = Vec::with_capacity(paths.len());
    let mut seen = HashSet::new();
    for path in paths {
        if !path.is_file() {
            continue;
        }
        let canon = std::fs::canonicalize(path).unwrap_or_else(|_| path.clone());
        let raw = canon.to_string_lossy();
        let clean_str = raw.strip_prefix(r"\\?\").unwrap_or(&raw).trim();
        if clean_str.is_empty() {
            continue;
        }
        let key = clean_str.to_ascii_lowercase();
        if seen.insert(key) {
            clean_paths.push(PathBuf::from(clean_str));
        }
    }
    if clean_paths.is_empty() {
        return DragOutOutcome::Failed("Không có tệp hợp lệ để kéo thả.".to_string());
    }

    if let Err(err) = unsafe { OleInitialize(None) } {
        return DragOutOutcome::Failed(format!("Không khởi tạo được OLE kéo thả: {err}"));
    }
    let _ole_guard = OleInitGuard(true);

    let first_parent = clean_paths[0].parent().map(Path::to_path_buf);
    let mut pidl_guards: Vec<PidlGuard> = Vec::with_capacity(clean_paths.len());
    for path in &clean_paths {
        if path.parent().map(Path::to_path_buf) != first_parent {
            continue;
        }
        let wide = to_wide_null(&path.to_string_lossy());
        let mut pidl: *mut ITEMIDLIST = std::ptr::null_mut();
        if unsafe { SHParseDisplayName(PCWSTR(wide.as_ptr()), None, &mut pidl, 0, None) }.is_ok()
            && !pidl.is_null()
        {
            pidl_guards.push(PidlGuard(pidl));
        }
    }
    if pidl_guards.is_empty() {
        return DragOutOutcome::Failed("Không tạo được định danh tệp để kéo thả.".to_string());
    }

    let Ok(parent_folder) =
        (unsafe { SHBindToParent::<IShellFolder>(pidl_guards[0].0, None) })
    else {
        return DragOutOutcome::Failed("Không truy cập được thư mục chứa tệp.".to_string());
    };

    let child_pidls: Vec<*const ITEMIDLIST> = pidl_guards
        .iter()
        .map(|g| unsafe { ILFindLastID(g.0) } as *const ITEMIDLIST)
        .filter(|p| !p.is_null())
        .collect();
    if child_pidls.is_empty() {
        return DragOutOutcome::Failed("Không tìm thấy định danh tệp con để kéo thả.".to_string());
    }

    let Ok(data_obj) =
        (unsafe { parent_folder.GetUIObjectOf::<IDataObject>(HWND::default(), &child_pidls, None) })
    else {
        return DragOutOutcome::Failed("Không tạo được đối tượng dữ liệu kéo thả.".to_string());
    };

    let drop_source: IDropSource = FileDropSource.into();
    let mut effect = DROPEFFECT::default();
    let hr = unsafe { DoDragDrop(&data_obj, &drop_source, DROPEFFECT_COPY, &mut effect) };
    if hr == DRAGDROP_S_DROP && effect != DROPEFFECT_NONE {
        DragOutOutcome::Dropped
    } else if hr == DRAGDROP_S_CANCEL || (hr == DRAGDROP_S_DROP && effect == DROPEFFECT_NONE) {
        DragOutOutcome::Cancelled
    } else {
        DragOutOutcome::Failed(format!("Kéo thả tệp thất bại (0x{:08X}).", hr.0 as u32))
    }
}

pub fn check_spelling_windows(text: &str) -> Vec<SpellErrorSpan> {
    if text.trim().is_empty() {
        return Vec::new();
    }

    let _com = ToastComGuard::init();
    let factory_res: std::result::Result<ISpellCheckerFactory, _> =
        unsafe { CoCreateInstance(&SpellCheckerFactory, None, CLSCTX_INPROC_SERVER) };
    let Ok(factory) = factory_res else {
        return Vec::new();
    };

    let lang_tag = if unsafe { factory.IsSupported(w!("vi-VN")) }.is_ok_and(|b| b.as_bool()) {
        w!("vi-VN")
    } else if unsafe { factory.IsSupported(w!("en-US")) }.is_ok_and(|b| b.as_bool()) {
        w!("en-US")
    } else {
        return Vec::new();
    };

    let Ok(checker) = (unsafe { factory.CreateSpellChecker(lang_tag) }) else {
        return Vec::new();
    };

    let utf16_units: Vec<u16> = text.encode_utf16().collect();
    let mut wide = utf16_units.clone();
    wide.push(0);

    let mut u16_to_char = Vec::with_capacity(utf16_units.len() + 1);
    let mut char_idx = 0usize;
    for ch in text.chars() {
        for _ in 0..ch.len_utf16() {
            u16_to_char.push(char_idx);
        }
        char_idx += 1;
    }
    u16_to_char.push(char_idx);

    let Ok(errors): std::result::Result<IEnumSpellingError, _> =
        (unsafe { checker.Check(PCWSTR(wide.as_ptr())) })
    else {
        return Vec::new();
    };

    let mut spans = Vec::new();
    loop {
        let mut err_opt: Option<ISpellingError> = None;
        let hr = unsafe { errors.Next(&mut err_opt) };
        if hr != S_OK {
            break;
        }
        let Some(err) = err_opt else {
            break;
        };

        let Ok(start_raw) = (unsafe { err.StartIndex() }) else {
            continue;
        };
        let Ok(len_raw) = (unsafe { err.Length() }) else {
            continue;
        };
        let Ok(action) = (unsafe { err.CorrectiveAction() }) else {
            continue;
        };
        if action == CORRECTIVE_ACTION_NONE || len_raw == 0 {
            continue;
        }

        let start_u16 = (start_raw as usize).min(utf16_units.len());
        let end_u16 = start_u16
            .saturating_add(len_raw as usize)
            .min(utf16_units.len());
        if end_u16 <= start_u16 {
            continue;
        }

        let start_char = u16_to_char[start_u16];
        let end_char = u16_to_char[end_u16];
        let len_chars = end_char.saturating_sub(start_char);
        if len_chars == 0 {
            continue;
        }

        let word = String::from_utf16_lossy(&utf16_units[start_u16..end_u16]);
        let mut suggestions = Vec::new();

        if action == CORRECTIVE_ACTION_REPLACE
            && let Ok(pwstr) = (unsafe { err.Replacement() })
            && !pwstr.is_null()
        {
            if let Ok(rep) = unsafe { pwstr.to_string() }
                && !rep.is_empty()
            {
                suggestions.push(rep);
            }
            unsafe { CoTaskMemFree(Some(pwstr.0.cast())) };
        }

        if action == CORRECTIVE_ACTION_GET_SUGGESTIONS {
            let mut word_wide = utf16_units[start_u16..end_u16].to_vec();
            word_wide.push(0);
            let enum_res: std::result::Result<IEnumString, _> =
                unsafe { checker.Suggest(PCWSTR(word_wide.as_ptr())) };
            if let Ok(enum_str) = enum_res {
                let mut buf = [PWSTR::null(); 6];
                let mut fetched = 0u32;
                let s_hr = unsafe { enum_str.Next(&mut buf, Some(&mut fetched)) };
                if (s_hr == S_OK || s_hr == S_FALSE) && fetched > 0 {
                    let count = (fetched as usize).min(buf.len());
                    for pwstr in &buf[..count] {
                        if !pwstr.is_null() {
                            if let Ok(s) = unsafe { pwstr.to_string() }
                                && !s.is_empty()
                                && !suggestions.contains(&s)
                            {
                                suggestions.push(s);
                            }
                            unsafe { CoTaskMemFree(Some(pwstr.0.cast())) };
                        }
                    }
                }
            }
        }

        spans.push(SpellErrorSpan {
            start_char,
            len_chars,
            word,
            suggestions,
        });
    }

    spans
}

pub fn reveal_in_explorer(path: &Path) {
    let abs = if path.is_relative() {
        std::path::absolute(path).unwrap_or_else(|_| path.to_path_buf())
    } else {
        path.to_path_buf()
    };
    let raw_str = abs.to_string_lossy();
    let clean = raw_str.strip_prefix(r"\\?\").unwrap_or(&raw_str);
    let sanitized = clean.replace('"', "");
    if sanitized.is_empty() {
        return;
    }
    let _ = std::process::Command::new("explorer.exe")
        .raw_arg(format!("/select,\"{sanitized}\""))
        .spawn();
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ui_lang_test_guard() -> std::sync::MutexGuard<'static, ()> {
        static LOCK: OnceLock<Mutex<()>> = OnceLock::new();
        LOCK.get_or_init(|| Mutex::new(()))
            .lock()
            .unwrap_or_else(|e| e.into_inner())
    }

    fn session_lock_test_guard() -> std::sync::MutexGuard<'static, ()> {
        static LOCK: OnceLock<Mutex<()>> = OnceLock::new();
        LOCK.get_or_init(|| Mutex::new(()))
            .lock()
            .unwrap_or_else(|e| e.into_inner())
    }

    #[test]
    fn embedded_ico_decodes_to_valid_hicon() {
        let hicon = try_create_icon_from_ico(EMBEDDED_ICO, 32);
        assert!(
            hicon.is_some(),
            "embedded zalo_rust.ico must yield a valid 32x32 HICON"
        );
        if let Some(icon) = hicon {
            let _ = unsafe { DestroyIcon(icon) };
        }
    }

    #[test]
    fn windows_semibold_and_bold_fonts_cover_vietnamese() {
        let ctx = egui::Context::default();
        load_vietnamese_fonts(&ctx).expect("Windows Segoe UI fonts must load");
        let semibold = egui::FontId::new(14.0, egui::FontFamily::Name(FONT_SEMIBOLD.into()));
        let bold = egui::FontId::new(14.0, egui::FontFamily::Name(FONT_BOLD.into()));
        let sample = "Đăng nhập Zalo đĐ ắằẳẵặ ếềểễệ ốồổỗộ ớờởỡợ ứừửữự ỳýỷỹỵ";
        let mut out = ctx.run_ui(egui::RawInput::default(), |ui| {
            ui.ctx().fonts_mut(|fonts| {
                for ch in sample.chars().filter(|c| !c.is_whitespace()) {
                    assert!(
                        fonts.has_glyph(&semibold, ch),
                        "Missing semibold glyph for '{ch}'"
                    );
                    assert!(fonts.has_glyph(&bold, ch), "Missing bold glyph for '{ch}'");
                }
            });
        });
        out.textures_delta.clear();
    }

    #[test]
    fn windows_fonts_register_segoe_ui_emoji_before_symbol() {
        let ctx = egui::Context::default();
        load_vietnamese_fonts(&ctx).expect("Windows Segoe UI fonts must load");
        let dir = fonts_dir().expect("Windows fonts dir");
        let has_emoji_font = dir.join("seguiemj.ttf").is_file();
        let has_symbol_font = dir.join("seguisym.ttf").is_file();

        let mut out = ctx.run_ui(egui::RawInput::default(), |ui| {
            ui.ctx().fonts_mut(|fonts| {
                let defs = fonts.definitions();
                assert!(defs.font_data.contains_key("Segoe UI"));
                if has_emoji_font {
                    assert!(defs.font_data.contains_key("Segoe UI Emoji"));
                }

                let prop = defs
                    .families
                    .get(&egui::FontFamily::Proportional)
                    .expect("Proportional font family");
                assert_eq!(prop.first().map(String::as_str), Some("Segoe UI"));
                if has_emoji_font {
                    assert_eq!(prop.get(1).map(String::as_str), Some("Segoe UI Emoji"));
                    if has_symbol_font {
                        let emoji_idx = prop.iter().position(|n| n == "Segoe UI Emoji").unwrap();
                        let sym_idx = prop.iter().position(|n| n == "Segoe UI Symbol").unwrap();
                        assert!(emoji_idx < sym_idx);
                    }
                }

                if has_emoji_font && has_symbol_font {
                    let mono = defs
                        .families
                        .get(&egui::FontFamily::Monospace)
                        .expect("Monospace font family");
                    let emoji_idx = mono.iter().position(|n| n == "Segoe UI Emoji").unwrap();
                    let sym_idx = mono.iter().position(|n| n == "Segoe UI Symbol").unwrap();
                    assert!(emoji_idx < sym_idx);
                }

                for family_key in [FONT_SEMIBOLD, FONT_BOLD] {
                    let chain = defs
                        .families
                        .get(&egui::FontFamily::Name(family_key.into()))
                        .expect("Named font family");
                    if has_emoji_font && has_symbol_font {
                        let emoji_idx = chain.iter().position(|n| n == "Segoe UI Emoji").unwrap();
                        let sym_idx = chain.iter().position(|n| n == "Segoe UI Symbol").unwrap();
                        assert!(emoji_idx < sym_idx);
                    }
                }
            });
        });
        out.textures_delta.clear();
    }

    #[test]
    fn tray_tooltip_and_balloon_click_state_transitions() {
        let _lang_guard = ui_lang_test_guard();
        set_ui_language("vi");
        let mut state = TrayInnerState::default();
        assert_eq!(state.tooltip_text(), "Zalo");

        state.update_status(3, true, true);
        assert_eq!(state.tooltip_text(), "Zalo — 3 tin nhắn chưa đọc");
        assert!(state.sound_muted);
        assert!(state.auto_start_enabled);

        // Left-click without active balloon toggles window.
        assert!(!state.handle_callback_event(WM_LBUTTONUP));
        assert_eq!(state.events.pop_front(), Some(TrayEvent::ToggleWindow));

        // Recording a notification preserves unread tooltip and focuses thread on balloon click.
        state.record_notification("Minh".into(), "Xin chào".into(), Some(("u_42", 0)));
        assert_eq!(state.tooltip_text(), "Zalo — 3 tin nhắn chưa đọc");
        assert!(state.handle_callback_event(NIN_BALLOONUSERCLICK));
        assert_eq!(
            state.events.pop_front(),
            Some(TrayEvent::FocusThread("u_42".into(), 0))
        );

        // Balloon click with no recorded thread falls back to ShowWindow.
        state.record_notification("Hệ thống".into(), "Tin mới".into(), None);
        assert!(state.handle_callback_event(NIN_BALLOONUSERCLICK));
        assert_eq!(state.events.pop_front(), Some(TrayEvent::ShowWindow));

        // WM_LBUTTONUP while balloon is active also focuses the notified thread.
        state.record_notification("Nhóm".into(), "Họp".into(), Some(("g_9", 1)));
        assert!(state.handle_callback_event(WM_LBUTTONUP));
        assert_eq!(
            state.events.pop_front(),
            Some(TrayEvent::FocusThread("g_9".into(), 1))
        );
    }

    #[test]
    fn single_instance_check_matches_current_exe() {
        let exe_lower = current_exe_filename_lower();
        assert!(exe_lower.ends_with(".exe"));
        assert!(is_matching_exe_process(std::process::id(), &exe_lower));
    }

    #[test]
    fn badged_tray_icon_renders_red_unread_dot_and_destroys_cleanly() {
        let mut pixels = vec![0u8; 32 * 32 * 4];
        overlay_unread_badge_bgra(&mut pixels, 32);
        let center_idx = (8 * 32 + 24) * 4;
        assert!(pixels[center_idx + 2] > 200, "red channel must dominate at dot center");
        assert!(pixels[center_idx + 1] < 80, "green channel must stay low inside dot");
        assert!(pixels[center_idx] < 80, "blue channel must stay low inside dot");
        assert_eq!(pixels[center_idx + 3], 255);

        let base = load_embedded_tray_icon();
        let badged = create_badged_tray_icon(base).expect("badged tray HICON should create cleanly");
        assert!(!badged.is_invalid());
        let _ = unsafe { DestroyIcon(badged) };

        let shared = TrayShared {
            state: Mutex::new(TrayInnerState::default()),
            hwnd: AtomicIsize::new(0),
            hicon: AtomicIsize::new(base.0 as isize),
            badge_hicon: AtomicIsize::new(0),
            icon_added: AtomicBool::new(false),
            hotkey_registered: AtomicBool::new(false),
            toggle_hotkey_registered: AtomicBool::new(false),
            session_notification_registered: AtomicBool::new(false),
            cleaned_up: AtomicBool::new(false),
            notify_lock: Mutex::new(()),
        };
        let (icon0, retired0) = shared.resolve_active_hicon(false);
        assert_eq!(icon0.0, base.0);
        assert!(retired0.is_none());

        let (icon1, retired1) = shared.resolve_active_hicon(true);
        assert_ne!(icon1.0, base.0);
        assert!(retired1.is_none());

        let (icon2, retired2) = shared.resolve_active_hicon(true);
        assert_eq!(icon2.0, icon1.0, "subsequent unread updates must reuse cached HICON");
        assert!(retired2.is_none());

        let (icon3, retired3) = shared.resolve_active_hicon(false);
        assert_eq!(icon3.0, base.0);
        let old = retired3.expect("clearing unread must return old dynamic HICON for DestroyIcon");
        assert_eq!(old.0, icon1.0);
        let _ = unsafe { DestroyIcon(old) };
        let _ = unsafe { DestroyIcon(base) };
    }

    #[test]
    fn window_geometry_sanitized_for_monitors_clamps_offscreen_coordinates() {
        let clamped = WindowGeometry {
            width: 1240.0,
            height: 800.0,
            x: Some(7600.0),
            y: Some(4200.0),
            maximized: false,
        }
        .sanitized_for_monitors();
        assert!(clamped.x.is_some_and(|x| x.is_finite() && x < 7600.0));
        assert!(clamped.y.is_some_and(|y| y.is_finite() && y < 4200.0));
    }

    #[test]
    fn helper_window_class_filter_skips_non_pumping_and_helper_classes() {
        assert!(is_ignored_helper_window_class("wgpu Device Class 7ff67c863db8"));
        assert!(is_ignored_helper_window_class("Winit Thread Event Target"));
        assert!(is_ignored_helper_window_class("ZaloRustTrayWindowClass"));
        assert!(is_ignored_helper_window_class(
            super::super::notify_popup_win::NOTIFY_POPUP_CLASS_NAME
        ));
        assert!(is_ignored_helper_window_class("IME"));
        assert!(is_ignored_helper_window_class("MSCTFIME UI"));
        assert!(!is_ignored_helper_window_class("Window Class"));
    }

    #[test]
    fn rapid_multi_thread_notifications_preserve_shown_click_targets() {
        let mut state = TrayInnerState::default();
        state.record_notification("Minh".into(), "Tin 1".into(), Some(("u_1", 0)));
        state.record_notification("Lan".into(), "Tin 2".into(), Some(("u_2", 0)));

        // First balloon shown is Minh (`u_1`); Lan (`u_2`) stays pending.
        let (title1, _) = state.take_next_balloon().expect("first balloon");
        assert_eq!(title1, "Minh");

        // Clicking while Minh's toast is active must focus `u_1`, not `u_2`.
        assert!(state.handle_callback_event(NIN_BALLOONUSERCLICK));
        assert_eq!(
            state.events.pop_front(),
            Some(TrayEvent::FocusThread("u_1".into(), 0))
        );

        // Next balloon shown is Lan (`u_2`).
        let (title2, _) = state.take_next_balloon().expect("second balloon");
        assert_eq!(title2, "Lan");

        // Rapid third notification replaces Lan's balloon (`NIN_BALLOONHIDE` retires `u_2`).
        state.record_notification("Nhóm".into(), "Tin 3".into(), Some(("g_3", 1)));
        let (title3, _) = state.take_next_balloon().expect("third balloon");
        assert_eq!(title3, "Nhóm");
        assert!(!state.handle_callback_event(NIN_BALLOONHIDE));

        // Clicking the remaining visible balloon focuses `g_3`.
        assert!(state.handle_callback_event(NIN_BALLOONUSERCLICK));
        assert_eq!(
            state.events.pop_front(),
            Some(TrayEvent::FocusThread("g_3".into(), 1))
        );

        // Subsequent tray click without active balloons toggles window.
        assert!(!state.handle_callback_event(WM_LBUTTONUP));
        assert_eq!(state.events.pop_front(), Some(TrayEvent::ToggleWindow));
    }

    #[test]
    fn clipboard_file_filter_excludes_directories_and_missing_paths() {
        let base = std::env::temp_dir().join(format!(
            "zalorust_clip_guard_{}",
            std::process::id()
        ));
        let sub_dir = base.join("folder");
        let file_path = base.join("doc.txt");
        let missing_path = base.join("missing.txt");
        let _ = std::fs::create_dir_all(&sub_dir);
        std::fs::write(&file_path, b"hello").expect("write temp file");

        let filtered = filter_clipboard_file_paths([
            PathBuf::new(),
            sub_dir.clone(),
            file_path.clone(),
            missing_path,
        ]);
        assert_eq!(filtered, vec![file_path.clone()]);

        let _ = std::fs::remove_file(&file_path);
        let _ = std::fs::remove_dir(&sub_dir);
        let _ = std::fs::remove_dir(&base);
    }

    #[test]
    fn system_dark_mode_check_executes_cleanly() {
        let _ = is_system_dark_mode();
    }

    #[test]
    fn winrt_toast_xml_escapes_special_chars_and_includes_existing_media() {
        let base = std::env::temp_dir().join(format!(
            "zalorust_toast_xml_{}",
            std::process::id()
        ));
        let _ = std::fs::create_dir_all(&base);
        let avt_path = base.join("my avatar.png");
        let img_path = base.join("photo#1.jpg");
        std::fs::write(&avt_path, b"png").expect("write temp avatar");
        std::fs::write(&img_path, b"jpg").expect("write temp image");

        let xml = build_winrt_toast_xml(
            "An & Bình <Nhóm>",
            "Xin chào \"Zalo\" & 'Rust'\x01",
            Some(&avt_path),
            Some(&img_path),
        );
        assert!(xml.contains("An &amp; Bình &lt;Nhóm&gt;"));
        assert!(xml.contains("Xin chào &quot;Zalo&quot; &amp; &apos;Rust&apos;"));
        assert!(!xml.contains('\x01'));
        assert!(xml.contains(r#"placement="appLogoOverride" hint-crop="circle""#));
        assert!(xml.contains("my%20avatar.png"));
        assert!(xml.contains(r#"placement="hero""#));
        assert!(xml.contains("photo%231.jpg"));
        assert!(xml.contains(r#"<audio silent="true"/>"#));

        let missing = base.join("missing.png");
        let plain_xml = build_winrt_toast_xml("Title", "Body", Some(&missing), None);
        assert!(!plain_xml.contains("appLogoOverride"));
        assert!(!plain_xml.contains("hero"));

        let _ = std::fs::remove_file(&avt_path);
        let _ = std::fs::remove_file(&img_path);
        let _ = std::fs::remove_dir(&base);
    }

    #[test]
    fn winrt_toast_xml_adds_png_extension_for_extensionless_cache_file() {
        let base = std::env::temp_dir().join(format!(
            "zalorust_toast_extless_{}",
            std::process::id()
        ));
        let _ = std::fs::create_dir_all(&base);
        let stem = format!("a1b2c3d4e5f6{:020x}", std::process::id());
        let extless_path = base.join(&stem);

        let mut png_bytes = Vec::new();
        let img = RgbaImage::from_pixel(2, 2, image::Rgba([0, 104, 255, 255]));
        img.write_to(&mut Cursor::new(&mut png_bytes), ImageFormat::Png)
            .expect("encode png");
        std::fs::write(&extless_path, &png_bytes).expect("write extensionless png");

        let xml = build_winrt_toast_xml("Title", "Body", Some(&extless_path), Some(&extless_path));
        let expected_suffix = format!("ZaloRust-toast-img/{stem}.png\"");
        assert!(xml.contains(r#"placement="appLogoOverride" hint-crop="circle" src="file:///"#));
        assert!(xml.contains(r#"placement="hero" src="file:///"#));
        assert_eq!(xml.matches(&expected_suffix).count(), 2);

        let copied_path = std::env::temp_dir()
            .join("ZaloRust-toast-img")
            .join(format!("{stem}.png"));
        assert!(copied_path.is_file());

        let _ = std::fs::remove_file(&copied_path);
        let _ = std::fs::remove_dir(std::env::temp_dir().join("ZaloRust-toast-img"));
        let _ = std::fs::remove_file(&extless_path);
        let _ = std::fs::remove_dir(&base);
    }

    #[test]
    fn tray_controller_updates_and_unregisters_screenshot_hotkey() {
        let tray = TrayController::new();
        // Disable hotkey (`vk = 0`) cleanly on the tray window's thread.
        assert!(tray.update_screenshot_hotkey(0, 0));
        // Re-register an ephemeral hotkey and immediately unregister it.
        let _ = tray.update_screenshot_hotkey(MOD_CONTROL.0 | MOD_ALT.0, u32::from(b'K'));
        assert!(tray.update_screenshot_hotkey(0, 0));
        tray.cleanup();
    }

    #[test]
    fn clipboard_paths_with_dirs_retains_files_and_directories() {
        let base = std::env::temp_dir().join(format!(
            "zalorust_clip_dirs_{}",
            std::process::id()
        ));
        let sub_dir = base.join("folder");
        let file_path = base.join("doc.txt");
        let missing_path = base.join("missing.txt");
        let _ = std::fs::create_dir_all(&sub_dir);
        std::fs::write(&file_path, b"hello").expect("write temp file");

        let filtered = filter_clipboard_paths_with_dirs([
            PathBuf::new(),
            sub_dir.clone(),
            file_path.clone(),
            missing_path,
        ]);
        assert_eq!(filtered, vec![sub_dir.clone(), file_path.clone()]);

        let _ = std::fs::remove_file(&file_path);
        let _ = std::fs::remove_dir(&sub_dir);
        let _ = std::fs::remove_dir(&base);
    }

    #[test]
    fn interactive_toast_xml_includes_launch_and_quick_reply_actions() {
        let _lang_guard = ui_lang_test_guard();
        set_ui_language("vi");
        let xml = build_winrt_toast_xml_for_thread(
            "Minh",
            "Đi ăn không?",
            None,
            None,
            Some("u_42"),
            0,
            true,
        );
        assert!(xml.contains(r#"<toast launch="thread=0:u_42">"#));
        assert!(xml.contains(r#"<input id="reply" type="text" placeHolderContent="Trả lời nhanh..."/>"#));
        assert!(xml.contains(r#"arguments="reply=0:u_42" activationType="foreground" hint-inputId="reply""#));
        assert!(xml.contains(r#"content="Đánh dấu đã đọc" arguments="mark_read=0:u_42" activationType="foreground""#));

        set_ui_language("en");
        let xml_en = build_winrt_toast_xml_for_thread(
            "Minh",
            "Lunch?",
            None,
            None,
            Some("u_42"),
            0,
            true,
        );
        assert!(xml_en.contains(r#"placeHolderContent="Quick reply...""#));
        assert!(xml_en.contains(r#"content="Send""#));
        assert!(xml_en.contains(r#"content="Mark as read" arguments="mark_read=0:u_42""#));
        set_ui_language("vi");

        let no_reply = build_winrt_toast_xml_for_thread(
            "Nhóm",
            "Tin mới",
            None,
            None,
            Some("g_9"),
            1,
            false,
        );
        assert!(no_reply.contains(r#"<toast launch="thread=1:g_9">"#));
        assert!(!no_reply.contains("<actions>"));
    }

    #[test]
    fn taskbar_badge_hicon_creates_and_destroys_cleanly() {
        assert!(create_taskbar_badge_icon(0).is_none());
        let hicon = create_taskbar_badge_icon(12).expect("non-zero badge HICON");
        assert!(!hicon.is_invalid());
        let _ = unsafe { DestroyIcon(hicon) };
    }

    #[test]
    fn windows_spellcheck_executes_safely_on_empty_and_sample_text() {
        assert!(check_spelling_windows("   ").is_empty());
        let spans = check_spelling_windows("hello wrld");
        for span in spans {
            assert!(span.len_chars > 0);
            assert!(!span.word.is_empty());
        }
    }

    #[test]
    fn windows_high_contrast_check_executes_cleanly() {
        let _ = is_windows_high_contrast();
        let _ = is_os_animations_enabled();
    }

    #[test]
    fn tray_controller_updates_and_unregisters_toggle_hotkey() {
        let tray = TrayController::new();
        assert!(tray.update_toggle_window_hotkey(0, 0));
        let _ = tray.update_toggle_window_hotkey(MOD_CONTROL.0 | MOD_ALT.0, u32::from(b'J'));
        assert!(tray.update_toggle_window_hotkey(0, 0));
        tray.cleanup();
    }

    #[test]
    fn toast_group_sanitization_stays_ascii_and_bounded() {
        let long_id = "nhóm_rất_dài_🔥_".repeat(10);
        let group = thread_toast_group(1, &long_id);
        assert!(!group.is_empty());
        assert!(group.len() <= 64);
        assert!(group.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-'));
        assert_eq!(thread_toast_group(0, "12345"), "t0_12345");
    }

    #[test]
    fn toast_activator_clsid_registry_path_and_propvariant_clsid_work() {
        assert_eq!(
            toast_activator_local_server_subkey(),
            "Software\\Classes\\CLSID\\{A7D94B2E-6F31-4C8B-9E12-5D4A8C3F210B}\\LocalServer32"
        );
        assert_eq!(
            format_local_server32_command(r"C:\Program Files\ZaloRust\ZaloRust.exe"),
            r#""C:\Program Files\ZaloRust\ZaloRust.exe""#
        );

        let pv = propvariant_from_clsid(ZALO_TOAST_ACTIVATOR_CLSID);
        let (vt, puuid) = unsafe {
            let inner = &pv.0.Anonymous.Anonymous;
            (inner.vt, inner.Anonymous.puuid)
        };
        assert_eq!(vt, VT_CLSID);
        assert!(!puuid.is_null());
        assert_eq!(unsafe { *puuid }, ZALO_TOAST_ACTIVATOR_CLSID);

        let factory: IClassFactory = ZaloToastActivatorFactory.into();
        let instance: INotificationActivationCallback =
            unsafe { factory.CreateInstance(None) }.expect("CreateInstance must yield INotificationActivationCallback");
        let _ = instance;
        unsafe { factory.LockServer(true) }.expect("LockServer must succeed");

        let _lang_guard = ui_lang_test_guard();
        set_ui_language("vi");
        let bg_actions = build_quick_reply_actions_xml(0, "u_42", true);
        assert!(bg_actions.contains(r#"activationType="background""#));
        assert!(bg_actions.contains(r#"arguments="reply=0:u_42""#));
        assert!(bg_actions.contains(r#"arguments="mark_read=0:u_42""#));
        let fg_actions = build_quick_reply_actions_xml(0, "u_42", false);
        assert!(fg_actions.contains(r#"activationType="foreground""#));
        assert!(fg_actions.contains(r#"arguments="reply=0:u_42""#));
        assert!(fg_actions.contains(r#"arguments="mark_read=0:u_42""#));
    }

    #[test]
    fn toast_com_activator_keeps_main_thread_ole_sta_compatible() {
        std::thread::spawn(|| {
            init_toast_com_activator();
            let ole_res = unsafe { OleInitialize(None) };
            assert!(
                ole_res.is_ok(),
                "OleInitialize must succeed on the thread after init_toast_com_activator: {ole_res:?}"
            );
            unsafe { OleUninitialize() };
            shutdown_toast_com_activator();
        })
        .join()
        .expect("COM STA regression thread panicked");
    }

    #[test]
    fn empty_toast_activation_pushes_show_window_and_power_resume_resets_once() {
        let _lock_guard = session_lock_test_guard();
        let mut queue = VecDeque::new();
        assert_eq!(
            process_toast_activation_with_queue("", None, Some(&mut queue)),
            (true, true)
        );
        assert_eq!(queue.pop_front(), Some(TrayEvent::ShowWindow));

        assert_eq!(
            process_toast_activation_with_queue("   ", None, Some(&mut queue)),
            (true, true)
        );
        assert_eq!(queue.pop_front(), Some(TrayEvent::ShowWindow));

        assert_eq!(
            process_toast_activation_with_queue("unknown_arg", None, Some(&mut queue)),
            (false, false)
        );
        assert!(queue.is_empty());

        let _ = take_power_resumed();
        assert!(!take_power_resumed());
        let _ = unsafe { tray_wnd_proc(HWND::default(), WM_POWERBROADCAST, WPARAM(0x04), LPARAM(0)) };
        assert!(!take_power_resumed());
        assert!(take_os_session_locked_event());
        assert!(!take_os_session_locked_event());

        let _ = unsafe {
            tray_wnd_proc(
                HWND::default(),
                WM_POWERBROADCAST,
                WPARAM(PBT_APMRESUMEAUTOMATIC),
                LPARAM(0),
            )
        };
        assert!(take_power_resumed());
        assert!(!take_power_resumed());

        let _ = unsafe {
            tray_wnd_proc(
                HWND::default(),
                WM_POWERBROADCAST,
                WPARAM(PBT_APMRESUMESUSPEND),
                LPARAM(0),
            )
        };
        assert!(take_power_resumed());
        assert!(!take_power_resumed());
    }

    #[test]
    fn dib_bytes_to_png_fixes_zero_alpha_dibv5_and_bitfields_without_alpha_mask() {
        let mut v5_zero = Vec::new();
        let v5_hdr = BITMAPV5HEADER {
            bV5Size: std::mem::size_of::<BITMAPV5HEADER>() as u32,
            bV5Width: 1,
            bV5Height: -1,
            bV5Planes: 1,
            bV5BitCount: 32,
            bV5Compression: BI_BITFIELDS,
            bV5SizeImage: 4,
            bV5RedMask: 0x00FF_0000,
            bV5GreenMask: 0x0000_FF00,
            bV5BlueMask: 0x0000_00FF,
            bV5AlphaMask: 0xFF00_0000,
            ..Default::default()
        };
        v5_zero.extend_from_slice(unsafe {
            std::slice::from_raw_parts(
                (&v5_hdr as *const BITMAPV5HEADER).cast::<u8>(),
                std::mem::size_of::<BITMAPV5HEADER>(),
            )
        });
        v5_zero.extend_from_slice(&[0x11, 0x22, 0x33, 0x00]);
        let png_zero = dib_bytes_to_png(&v5_zero).expect("v5 zero alpha png");
        let img_zero = image::load_from_memory_with_format(&png_zero, ImageFormat::Png)
            .expect("decode zero alpha png")
            .to_rgba8();
        assert_eq!(img_zero.get_pixel(0, 0).0, [0x33, 0x22, 0x11, 0xFF]);

        let mut v5_alpha = Vec::new();
        let v5_hdr_alpha = BITMAPV5HEADER {
            bV5Width: 2,
            ..v5_hdr
        };
        v5_alpha.extend_from_slice(unsafe {
            std::slice::from_raw_parts(
                (&v5_hdr_alpha as *const BITMAPV5HEADER).cast::<u8>(),
                std::mem::size_of::<BITMAPV5HEADER>(),
            )
        });
        v5_alpha.extend_from_slice(&[0x10, 0x20, 0x30, 0x00, 0x40, 0x50, 0x60, 0x80]);
        let png_alpha = dib_bytes_to_png(&v5_alpha).expect("v5 real alpha png");
        let img_alpha = image::load_from_memory_with_format(&png_alpha, ImageFormat::Png)
            .expect("decode real alpha png")
            .to_rgba8();
        assert_eq!(img_alpha.get_pixel(0, 0).0, [0x30, 0x20, 0x10, 0x00]);
        assert_eq!(img_alpha.get_pixel(1, 0).0, [0x60, 0x50, 0x40, 0x80]);

        let mut bitfields_no_alpha = Vec::new();
        let info_hdr = BITMAPINFOHEADER {
            biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
            biWidth: 1,
            biHeight: -1,
            biPlanes: 1,
            biBitCount: 32,
            biCompression: BI_BITFIELDS.0,
            biSizeImage: 4,
            ..Default::default()
        };
        bitfields_no_alpha.extend_from_slice(unsafe {
            std::slice::from_raw_parts(
                (&info_hdr as *const BITMAPINFOHEADER).cast::<u8>(),
                std::mem::size_of::<BITMAPINFOHEADER>(),
            )
        });
        bitfields_no_alpha.extend_from_slice(&0x00FF_0000u32.to_le_bytes());
        bitfields_no_alpha.extend_from_slice(&0x0000_FF00u32.to_le_bytes());
        bitfields_no_alpha.extend_from_slice(&0x0000_00FFu32.to_le_bytes());
        bitfields_no_alpha.extend_from_slice(&[0x10, 0x20, 0x30, 0x42]);
        let png_bf = dib_bytes_to_png(&bitfields_no_alpha).expect("bitfields no alpha png");
        let img_bf = image::load_from_memory_with_format(&png_bf, ImageFormat::Png)
            .expect("decode bitfields png")
            .to_rgba8();
        assert_eq!(img_bf.get_pixel(0, 0).0, [0x30, 0x20, 0x10, 0xFF]);
    }

    #[test]
    fn build_hdrop_bytes_encodes_dropfiles_header_and_double_nul_utf16() {
        let p1 = Path::new(r"C:\test\a.txt");
        let p2 = Path::new(r"D:\b.png");
        let bytes = build_hdrop_bytes(&[p1, p2]);
        let header_size = std::mem::size_of::<DROPFILES>();
        assert_eq!(header_size, 20);
        assert!(bytes.len() > header_size + 2);

        let p_files = u32::from_le_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]);
        let pt_x = i32::from_le_bytes([bytes[4], bytes[5], bytes[6], bytes[7]]);
        let pt_y = i32::from_le_bytes([bytes[8], bytes[9], bytes[10], bytes[11]]);
        let f_nc = i32::from_le_bytes([bytes[12], bytes[13], bytes[14], bytes[15]]);
        let f_wide = i32::from_le_bytes([bytes[16], bytes[17], bytes[18], bytes[19]]);
        assert_eq!(p_files, 20);
        assert_eq!((pt_x, pt_y), (0, 0));
        assert_eq!(f_nc, 0);
        assert_eq!(f_wide, 1);

        let utf16_units: Vec<u16> = bytes[header_size..]
            .as_chunks::<2>()
            .0
            .iter()
            .map(|c| u16::from_le_bytes(*c))
            .collect();
        let mut expected: Vec<u16> = r"C:\test\a.txt".encode_utf16().collect();
        expected.push(0);
        expected.extend(r"D:\b.png".encode_utf16());
        expected.push(0);
        expected.push(0);
        assert_eq!(utf16_units, expected);
    }

    #[test]
    fn normalize_clipboard_newlines_converts_crlf_and_cr_to_lf() {
        assert_eq!(
            normalize_clipboard_newlines("line1\r\nline2\rline3\nline4".to_string()),
            "line1\nline2\nline3\nline4"
        );
        assert_eq!(
            normalize_clipboard_newlines("already\nlf\nonly".to_string()),
            "already\nlf\nonly"
        );
        assert_eq!(
            normalize_clipboard_newlines("\r\n\r\n".to_string()),
            "\n\n"
        );
    }

    #[test]
    fn set_ui_language_switches_windows_labels_and_tray_tooltip() {
        let _lang_guard = ui_lang_test_guard();
        set_ui_language("vi");
        assert_eq!(win_tr("Mở Zalo", "Open Zalo"), "Mở Zalo");
        assert_eq!(format_tray_tooltip(0), "Zalo");
        assert_eq!(format_tray_tooltip(4), "Zalo — 4 tin nhắn chưa đọc");

        set_ui_language("EN");
        assert_eq!(win_tr("Mở Zalo", "Open Zalo"), "Open Zalo");
        assert_eq!(format_tray_tooltip(0), "Zalo");
        assert_eq!(format_tray_tooltip(4), "Zalo — 4 unread messages");

        set_ui_language("vi");
        assert_eq!(win_tr("Thoát", "Exit"), "Thoát");
    }

    #[test]
    fn os_session_locked_event_triggers_on_suspend_and_wts_lock() {
        let _lock_guard = session_lock_test_guard();
        let _ = take_os_session_locked_event();
        assert!(!take_os_session_locked_event());

        let _ = unsafe {
            tray_wnd_proc(
                HWND::default(),
                WM_POWERBROADCAST,
                WPARAM(PBT_APMSUSPEND),
                LPARAM(0),
            )
        };
        assert!(take_os_session_locked_event());
        assert!(!take_os_session_locked_event());

        let _ = unsafe {
            tray_wnd_proc(HWND::default(), WM_WTSSESSION_CHANGE, WPARAM(0x08), LPARAM(0))
        };
        assert!(!take_os_session_locked_event());

        let _ = unsafe {
            tray_wnd_proc(
                HWND::default(),
                WM_WTSSESSION_CHANGE,
                WPARAM(WTS_SESSION_LOCK),
                LPARAM(0),
            )
        };
        assert!(take_os_session_locked_event());
        assert!(!take_os_session_locked_event());
    }

    #[test]
    fn trim_process_memory_executes_cleanly() {
        trim_process_memory();
    }

    #[test]
    fn trim_png_to_iend_validates_structure_and_strips_trailing_padding() {
        let img = RgbaImage::from_pixel(1, 1, image::Rgba([10, 20, 30, 255]));
        let mut valid_png = Vec::new();
        img.write_to(&mut Cursor::new(&mut valid_png), ImageFormat::Png)
            .expect("encode valid png");

        assert_eq!(trim_png_to_iend(&valid_png), Some(valid_png.clone()));

        let mut padded = valid_png.clone();
        padded.extend_from_slice(&[0x00, 0x00, 0x00, 0xDE, 0xAD, 0xBE, 0xEF]);
        let trimmed = trim_png_to_iend(&padded).expect("trimmed png");
        assert_eq!(trimmed, valid_png);
        let decoded = image::load_from_memory_with_format(&trimmed, ImageFormat::Png)
            .expect("decode trimmed png")
            .to_rgba8();
        assert_eq!(decoded.get_pixel(0, 0).0, [10, 20, 30, 255]);

        assert!(trim_png_to_iend(&valid_png[..valid_png.len() - 1]).is_none());
        assert!(trim_png_to_iend(&valid_png[..12]).is_none());
        assert!(trim_png_to_iend(b"\x89PNG\r\n\x1a\n").is_none());
        assert!(trim_png_to_iend(b"").is_none());
        assert!(trim_png_to_iend(b"not a png payload").is_none());

        // Missing IHDR: signature followed directly by IEND.
        let mut missing_ihdr = b"\x89PNG\r\n\x1a\n".to_vec();
        missing_ihdr.extend_from_slice(&[0, 0, 0, 0, b'I', b'E', b'N', b'D', 0xAE, 0x42, 0x60, 0x82]);
        assert!(trim_png_to_iend(&missing_ihdr).is_none());

        // Missing IEND: valid signature + IHDR + IDAT truncated before IEND.
        assert!(trim_png_to_iend(&valid_png[..valid_png.len() - 12]).is_none());
    }

    #[test]
    fn thread_toast_tag_replaces_per_thread_and_uses_general_msg_fallback() {
        assert_eq!(
            thread_toast_group_and_tag(0, Some("u_42")),
            ("t0_u_42".to_string(), "t0_u_42".to_string())
        );
        assert_eq!(
            thread_toast_group_and_tag(1, Some("  g_9  ")),
            ("t1_g_9".to_string(), "t1_g_9".to_string())
        );
        assert_eq!(
            thread_toast_group_and_tag(0, None),
            ("general".to_string(), "general_msg".to_string())
        );
        assert_eq!(
            thread_toast_group_and_tag(0, Some("   ")),
            ("general".to_string(), "general_msg".to_string())
        );
    }

    #[test]
    fn toast_activation_queue_focus_and_mark_read_behavior() {
        let mut queue = VecDeque::new();
        assert_eq!(
            process_toast_activation_with_queue("mark_read=0:u_42", None, Some(&mut queue)),
            (true, false)
        );
        assert!(queue.is_empty());

        assert_eq!(
            process_toast_activation_with_queue("reply=0:u_42", Some("OK"), Some(&mut queue)),
            (true, false)
        );
        assert!(queue.is_empty());

        assert_eq!(
            process_toast_activation_with_queue("lock", None, Some(&mut queue)),
            (true, false)
        );
        assert!(queue.is_empty());

        assert_eq!(
            process_toast_activation_with_queue("thread=0:u_42", None, Some(&mut queue)),
            (true, true)
        );
        assert!(queue.is_empty());
    }

    #[test]
    fn duplicate_toast_activation_suppresses_within_500ms_and_allows_after() {
        let t0 = std::time::Instant::now();
        assert!(!is_duplicate_toast_activation("mark_read=0:dedup_u1", None, t0));
        assert!(is_duplicate_toast_activation(
            "  mark_read=0:dedup_u1 ",
            None,
            t0 + Duration::from_millis(200)
        ));
        assert!(!is_duplicate_toast_activation(
            "mark_read=0:dedup_u1",
            None,
            t0 + Duration::from_millis(500)
        ));
        assert!(!is_duplicate_toast_activation(
            "thread=0:dedup_u2",
            None,
            t0 + Duration::from_millis(550)
        ));
        assert!(!is_duplicate_toast_activation(
            "reply=0:dedup_u3",
            Some("  hi  "),
            t0 + Duration::from_millis(600)
        ));
        assert!(is_duplicate_toast_activation(
            "reply=0:dedup_u3",
            Some("hi"),
            t0 + Duration::from_millis(750)
        ));
        assert!(!is_duplicate_toast_activation(
            "reply=0:dedup_u3",
            Some("different"),
            t0 + Duration::from_millis(760)
        ));
    }

    #[test]
    fn tray_double_click_suppresses_trailing_lbuttonup_within_600ms() {
        let mut state = TrayInnerState::default();
        let t0 = std::time::Instant::now();

        assert!(state.handle_callback_event_at(WM_LBUTTONDBLCLK, t0));
        assert_eq!(state.events.pop_front(), Some(TrayEvent::ShowWindow));

        assert!(!state.handle_callback_event_at(WM_LBUTTONUP, t0 + Duration::from_millis(120)));
        assert!(state.events.is_empty());

        assert!(state.handle_callback_event_at(WM_LBUTTONDBLCLK, t0 + Duration::from_millis(1000)));
        assert_eq!(state.events.pop_front(), Some(TrayEvent::ShowWindow));

        assert!(!state.handle_callback_event_at(WM_LBUTTONUP, t0 + Duration::from_millis(1600)));
        assert_eq!(state.events.pop_front(), Some(TrayEvent::ToggleWindow));
    }

    #[test]
    fn zalo_uri_protocol_registry_helpers_accept_new_and_legacy_commands() {
        let exe = r"C:\Program Files\ZaloRust\ZaloRust.exe";
        assert_eq!(
            unsafe { ZALO_URI_DEFAULT_ICON_KEY.to_string() }.expect("default icon key"),
            r"Software\Classes\zalo\DefaultIcon"
        );
        assert_eq!(
            format_zalo_uri_default_icon(exe),
            r#""C:\Program Files\ZaloRust\ZaloRust.exe",0"#
        );
        assert_eq!(
            format_zalo_uri_command(exe),
            r#""C:\Program Files\ZaloRust\ZaloRust.exe" "--" "%1""#
        );
        assert!(is_zalo_uri_command_for_exe(
            r#"  "C:\PROGRAM FILES\ZaloRust\ZaloRust.exe" "--" "%1"  "#,
            exe
        ));
        assert!(is_zalo_uri_command_for_exe(
            r#""C:\Program Files\ZaloRust\ZaloRust.exe" "%1""#,
            exe
        ));
        assert!(!is_zalo_uri_command_for_exe(
            r#""C:\Other\ZaloRust.exe" "--" "%1""#,
            exe
        ));
        assert!(!is_zalo_uri_command_for_exe("", exe));
        assert!(!is_zalo_uri_command_for_exe(r#""C:\Program Files\ZaloRust\ZaloRust.exe" "--" "%1""#, ""));
    }

    #[test]
    fn extract_exe_from_uri_command_parses_quoted_and_unquoted_paths() {
        assert_eq!(
            extract_exe_from_uri_command(r#""C:\Program Files\ZaloRust\ZaloRust.exe" "--" "%1""#),
            Some(r"C:\Program Files\ZaloRust\ZaloRust.exe".to_string())
        );
        assert_eq!(
            extract_exe_from_uri_command(r#"  "C:\Users\Demo\Zalo.exe" "%1"  "#),
            Some(r"C:\Users\Demo\Zalo.exe".to_string())
        );
        assert_eq!(
            extract_exe_from_uri_command(r#"C:\Program Files\Zalo\Zalo.EXE %1"#),
            Some(r"C:\Program Files\Zalo\Zalo.EXE".to_string())
        );
        assert_eq!(
            extract_exe_from_uri_command(r#"C:\dir.exe\Zalo.exe "%1""#),
            Some(r"C:\dir.exe\Zalo.exe".to_string())
        );
        assert_eq!(
            extract_exe_from_uri_command(r"my-launcher --open %1"),
            Some("my-launcher".to_string())
        );
        assert_eq!(extract_exe_from_uri_command(""), None);
        assert_eq!(extract_exe_from_uri_command("   "), None);
        assert_eq!(extract_exe_from_uri_command(r#""   " "%1""#), None);
        assert_eq!(extract_exe_from_uri_command(r#""C:\unclosed.exe"#), None);
    }

    #[test]
    fn is_zalo_rust_uri_command_matches_only_zalorust_executable() {
        assert!(is_zalo_rust_uri_command(
            r#""C:\Program Files\ZaloRust\ZaloRust.exe" "--" "%1""#
        ));
        assert!(is_zalo_rust_uri_command(
            r"C:\Portable Tools\ZALORUST.EXE %1"
        ));
        assert!(!is_zalo_rust_uri_command(
            r#""C:\Users\Demo\AppData\Local\Programs\Zalo\Zalo.exe" "%1""#
        ));
        assert!(!is_zalo_rust_uri_command(
            r#""C:\ZaloRust\Helper.exe" "%1""#
        ));
        assert!(!is_zalo_rust_uri_command(""));
    }

    #[test]
    fn zalo_uri_backup_json_roundtrip_preserves_fields() {
        let with_values = ZaloUriBackup {
            root_default: Some("URL:Zalo Protocol".to_string()),
            root_default_expand: false,
            url_protocol: Some(String::new()),
            default_icon: Some(r"%LOCALAPPDATA%\Programs\Zalo\Zalo.exe,0".to_string()),
            default_icon_expand: true,
            command: r#""%LOCALAPPDATA%\Programs\Zalo\Zalo.exe" "%1""#.to_string(),
            command_expand: true,
        };
        let encoded = serde_json::to_string_pretty(&with_values).expect("serialize backup");
        let decoded: ZaloUriBackup = serde_json::from_str(&encoded).expect("deserialize backup");
        assert_eq!(decoded, with_values);

        let minimal = ZaloUriBackup {
            root_default: None,
            root_default_expand: false,
            url_protocol: None,
            default_icon: None,
            default_icon_expand: false,
            command: r#""C:\Apps\Zalo\Zalo.exe" "%1""#.to_string(),
            command_expand: false,
        };
        let min_encoded = serde_json::to_string(&minimal).expect("serialize minimal backup");
        let min_decoded: ZaloUriBackup =
            serde_json::from_str(&min_encoded).expect("deserialize minimal backup");
        assert_eq!(min_decoded, minimal);
    }
}
