use std::collections::VecDeque;
use std::path::{Path, PathBuf};
use std::process::Child;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, Weak};

use tokio::sync::mpsc;
use zalo_proto::api::voip::{decode_zcall_ipc_frame, encode_zcall_ipc_frame, split_zcall_ipc_stream};

static PIPE_SEQ: AtomicU64 = AtomicU64::new(1);
static BRIDGE_ID_SEQ: AtomicU64 = AtomicU64::new(1);

const MAX_PENDING_PRE_READY: usize = 128;

/// ZaloCall.exe call media type constants matching `OU7N` / `ZaloCall.exe` IPC spec.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(i32)]
pub enum VoipCallType {
    Audio1v1 = 1,
    Video1v1 = 3,
    GroupAudio = 5,
    GroupVideo = 6,
}

/// Acoustic / calibration settings sent in the `ZaloCall.exe` `init` payload (`cal`).
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct VoipCalConfig {
    pub aec: bool,
    pub ns: bool,
    pub agc: bool,
    pub noise_gate: bool,
}

impl Default for VoipCalConfig {
    fn default() -> Self {
        Self {
            aec: true,
            ns: true,
            agc: true,
            noise_gate: true,
        }
    }
}

impl VoipCalConfig {
    /// Builds `ZaloCall.exe` calibration flags from microphone DSP settings.
    pub fn from_dsp(noise_gate: bool, auto_gain: bool) -> Self {
        Self {
            aec: true,
            ns: noise_gate,
            agc: auto_gain,
            noise_gate,
        }
    }
}

/// Startup configuration passed into `ZaloCall.exe` after `"native-ready"`.
#[derive(Debug, Clone)]
pub struct VoipInitConfig {
    pub uid: String,
    pub name: String,
    pub avatar: String,
    pub client_version: u32,
    pub language: String,
    pub log_dir: PathBuf,
    pub dump_dir: Option<PathBuf>,
    pub audio_input_device: Option<String>,
    pub audio_output_device: Option<String>,
    pub video_device: Option<String>,
    pub cal: VoipCalConfig,
}

impl Default for VoipInitConfig {
    fn default() -> Self {
        Self {
            uid: String::new(),
            name: String::new(),
            avatar: String::new(),
            client_version: 697,
            language: "vi".to_string(),
            log_dir: PathBuf::from("logs").join("voip"),
            dump_dir: None,
            audio_input_device: None,
            audio_output_device: None,
            video_device: None,
            cal: VoipCalConfig::default(),
        }
    }
}

impl VoipInitConfig {
    /// Creates a `VoipInitConfig` with required identity/log fields and sensible defaults.
    pub fn new(
        uid: impl Into<String>,
        name: impl Into<String>,
        avatar: impl Into<String>,
        log_dir: PathBuf,
    ) -> Self {
        Self {
            uid: uid.into(),
            name: name.into(),
            avatar: avatar.into(),
            log_dir,
            ..Default::default()
        }
    }
}

/// Asynchronous events emitted by the `ZaloCall.exe` Named Pipe bridge.
#[derive(Debug, Clone)]
pub enum VoipBridgeEvent {
    NativeReady,
    CallStateChanged {
        in_call: bool,
    },
    SendSignal {
        cmd: i32,
        data: serde_json::Value,
    },
    RequestAliasName {
        data: serde_json::Value,
    },
    RequestServerTime {
        data: serde_json::Value,
    },
    RequestAddUser {
        is_friend: bool,
        data: serde_json::Value,
    },
    RequestUploadLog {
        is_group: bool,
        data: serde_json::Value,
    },
    ShowNotification {
        data: serde_json::Value,
    },
    ShowError {
        error: String,
        data: serde_json::Value,
    },
    ShowPopup {
        header: String,
        content: String,
        data: serde_json::Value,
    },
    KillMe,
    Exited(String),
}

const VOIP_RUNTIME_MANIFEST_FILE: &str = "voip_runtime.json";

/// Core binaries and plugins strictly required for `ZaloCall.exe` to boot and attach Qt.
pub const VOIP_CORE_REQUIRED_FILES: &[&str] = &[
    "ZaloCall.exe",
    "Qt5Core.dll",
    "Qt5Gui.dll",
    "Qt5Widgets.dll",
    "Qt5Multimedia.dll",
    "Qt5Network.dll",
    "Qt5WinExtras.dll",
    "msvcp140.dll",
    "vcruntime140.dll",
    "platforms/qwindows.dll",
];

/// Full 27-file minimal VoIP sidecar runtime manifest staged into `%LOCALAPPDATA%\ZaloRust\voip`.
pub const VOIP_RUNTIME_FILES: &[&str] = &[
    "ZaloCall.exe",
    "Qt5Core.dll",
    "Qt5Gui.dll",
    "Qt5Widgets.dll",
    "Qt5Multimedia.dll",
    "Qt5Network.dll",
    "Qt5WinExtras.dll",
    "Qt5Svg.dll",
    "msvcp140.dll",
    "vcruntime140.dll",
    "libEGL.dll",
    "libGLESV2.dll",
    "D3Dcompiler_47.dll",
    "opengl32sw.dll",
    "platforms/qwindows.dll",
    "styles/qwindowsvistastyle.dll",
    "audio/qtaudio_wasapi.dll",
    "audio/qtaudio_windows.dll",
    "mediaservice/dsengine.dll",
    "mediaservice/wmfengine.dll",
    "mediaservice/qtmedia_audioengine.dll",
    "iconengines/qsvgicon.dll",
    "imageformats/qsvg.dll",
    "imageformats/qico.dll",
    "imageformats/qjpeg.dll",
    "imageformats/qwebp.dll",
    "imageformats/qgif.dll",
];

#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
struct VoipRuntimeManifest {
    source_version: Option<String>,
    zalo_call_size: u64,
    zalo_call_modified_ms: i64,
    staged_files: usize,
}

fn join_rel_path(base: &Path, rel: &str) -> PathBuf {
    let mut path = base.to_path_buf();
    for segment in rel.split('/') {
        if !segment.is_empty() {
            path.push(segment);
        }
    }
    path
}

fn system_time_to_millis(t: std::time::SystemTime) -> i64 {
    match t.duration_since(std::time::UNIX_EPOCH) {
        Ok(d) => i64::try_from(d.as_millis()).unwrap_or(i64::MAX),
        Err(e) => -i64::try_from(e.duration().as_millis()).unwrap_or(i64::MAX),
    }
}

fn file_size_and_modified_ms(path: &Path) -> std::io::Result<(u64, i64)> {
    let meta = std::fs::metadata(path)?;
    let modified_ms = meta.modified().map(system_time_to_millis).unwrap_or(0);
    Ok((meta.len(), modified_ms))
}

fn tmp_staging_path(dest: &Path) -> PathBuf {
    let mut os = dest.as_os_str().to_os_string();
    os.push(".tmp");
    PathBuf::from(os)
}

fn replace_from_tmp(tmp_path: &Path, dst_path: &Path) -> anyhow::Result<()> {
    if std::fs::rename(tmp_path, dst_path).is_err() {
        let _ = std::fs::remove_file(dst_path);
        if std::fs::rename(tmp_path, dst_path).is_err() {
            let copy_res = std::fs::copy(tmp_path, dst_path);
            let _ = std::fs::remove_file(tmp_path);
            copy_res?;
        }
    }
    Ok(())
}

fn copy_file_via_tmp(src_path: &Path, dst_path: &Path) -> anyhow::Result<()> {
    if let Some(parent) = dst_path.parent()
        && !parent.as_os_str().is_empty()
    {
        std::fs::create_dir_all(parent)?;
    }
    let tmp_path = tmp_staging_path(dst_path);
    let _ = std::fs::remove_file(&tmp_path);
    if let Err(err) = std::fs::copy(src_path, &tmp_path) {
        let _ = std::fs::remove_file(&tmp_path);
        return Err(err.into());
    }
    replace_from_tmp(&tmp_path, dst_path)
}

fn write_bytes_via_tmp(dst_path: &Path, bytes: &[u8]) -> anyhow::Result<()> {
    if let Some(parent) = dst_path.parent()
        && !parent.as_os_str().is_empty()
    {
        std::fs::create_dir_all(parent)?;
    }
    let tmp_path = tmp_staging_path(dst_path);
    let _ = std::fs::remove_file(&tmp_path);
    if let Err(err) = std::fs::write(&tmp_path, bytes) {
        let _ = std::fs::remove_file(&tmp_path);
        return Err(err.into());
    }
    replace_from_tmp(&tmp_path, dst_path)
}

fn should_skip_stage_copy(src: &Path, dst: &Path) -> bool {
    let Ok(src_meta) = std::fs::metadata(src) else {
        return false;
    };
    let Ok(dst_meta) = std::fs::metadata(dst) else {
        return false;
    };
    if !dst_meta.is_file() || dst_meta.len() != src_meta.len() {
        return false;
    }
    match (src_meta.modified(), dst_meta.modified()) {
        (Ok(src_t), Ok(dst_t)) => dst_t >= src_t,
        _ => false,
    }
}

/// Returns `true` when every core runtime file in `VOIP_CORE_REQUIRED_FILES` exists under `dir`.
pub fn is_voip_runtime_complete(dir: &Path) -> bool {
    dir.is_dir()
        && VOIP_CORE_REQUIRED_FILES
            .iter()
            .all(|rel| join_rel_path(dir, rel).is_file())
}

/// Stages the minimal 27-file VoIP sidecar runtime from `source_dir` into `target_dir`.
pub fn stage_private_voip_runtime_from_dir(
    source_dir: &Path,
    target_dir: &Path,
    source_version: Option<&str>,
) -> anyhow::Result<PathBuf> {
    if !is_voip_runtime_complete(source_dir) {
        anyhow::bail!(
            "VoIP runtime source directory is incomplete: {}",
            source_dir.display()
        );
    }
    std::fs::create_dir_all(target_dir)?;

    let source_exe = source_dir.join("ZaloCall.exe");
    let (zalo_call_size, zalo_call_modified_ms) = file_size_and_modified_ms(&source_exe)?;

    let mut staged_files = 0usize;
    for rel in VOIP_RUNTIME_FILES {
        let src_path = join_rel_path(source_dir, rel);
        if !src_path.is_file() {
            continue;
        }
        let dst_path = join_rel_path(target_dir, rel);
        if !should_skip_stage_copy(&src_path, &dst_path) {
            copy_file_via_tmp(&src_path, &dst_path)?;
        }
        staged_files += 1;
    }

    if !is_voip_runtime_complete(target_dir) {
        anyhow::bail!(
            "Staged VoIP runtime directory is incomplete: {}",
            target_dir.display()
        );
    }

    let manifest = VoipRuntimeManifest {
        source_version: source_version
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string),
        zalo_call_size,
        zalo_call_modified_ms,
        staged_files,
    };
    let manifest_json = serde_json::to_vec_pretty(&manifest)?;
    write_bytes_via_tmp(&target_dir.join(VOIP_RUNTIME_MANIFEST_FILE), &manifest_json)?;

    Ok(target_dir.join("ZaloCall.exe"))
}

#[cfg(any(windows, test))]
fn parse_dot_version_tuple(ver: &str) -> Option<Vec<u32>> {
    let mut parts = Vec::new();
    for seg in ver.split('.') {
        let num = seg.parse::<u32>().ok()?;
        parts.push(num);
    }
    (!parts.is_empty()).then_some(parts)
}

#[cfg(any(windows, test))]
fn parse_version_tuple(name: &str) -> Option<Vec<u32>> {
    let ver = name.strip_prefix("Zalo-")?;
    parse_dot_version_tuple(ver)
}

#[cfg(any(windows, test))]
fn extract_zalo_version_from_path(exe_path: &Path) -> Option<String> {
    exe_path.ancestors().find_map(|anc| {
        let fname = anc.file_name()?.to_str()?;
        parse_version_tuple(fname)?;
        Some(fname.strip_prefix("Zalo-").unwrap_or(fname).to_string())
    })
}

#[cfg(any(windows, test))]
fn versions_differ(a: Option<&str>, b: Option<&str>) -> bool {
    match (a, b) {
        (None, None) => false,
        (Some(x), Some(y)) => {
            let tx = parse_dot_version_tuple(x.trim().strip_prefix("Zalo-").unwrap_or(x.trim()));
            let ty = parse_dot_version_tuple(y.trim().strip_prefix("Zalo-").unwrap_or(y.trim()));
            match (tx, ty) {
                (Some(vx), Some(vy)) => vx != vy,
                _ => x.trim() != y.trim(),
            }
        }
        _ => true,
    }
}

#[cfg(any(windows, test))]
fn read_voip_runtime_manifest(dir: &Path) -> Option<VoipRuntimeManifest> {
    let bytes = std::fs::read(dir.join(VOIP_RUNTIME_MANIFEST_FILE)).ok()?;
    serde_json::from_slice(&bytes).ok()
}

#[cfg(any(windows, test))]
fn voip_runtime_needs_refresh(
    target_dir: &Path,
    official_exe: &Path,
    source_version: Option<&str>,
) -> bool {
    let Some(manifest) = read_voip_runtime_manifest(target_dir) else {
        return true;
    };
    let Ok((official_size, official_modified_ms)) = file_size_and_modified_ms(official_exe) else {
        return false;
    };
    versions_differ(source_version, manifest.source_version.as_deref())
        || official_size != manifest.zalo_call_size
        || official_modified_ms > manifest.zalo_call_modified_ms
}

#[cfg(windows)]
fn discover_official_zalo_call_exe() -> Option<PathBuf> {
    let mut bases = Vec::new();
    if let Some(local) = std::env::var_os("LOCALAPPDATA").filter(|v| !v.is_empty()) {
        bases.push(PathBuf::from(local).join("Programs").join("Zalo"));
    }
    bases.push(PathBuf::from(r"C:\Program Files\Zalo"));
    bases.push(PathBuf::from(r"C:\Program Files (x86)\Zalo"));

    let mut versioned: Vec<(Vec<u32>, PathBuf)> = Vec::new();
    let mut fallbacks: Vec<PathBuf> = Vec::new();

    for base in bases {
        if let Ok(entries) = std::fs::read_dir(&base) {
            for entry in entries.flatten() {
                let path = entry.path();
                if path.is_dir()
                    && let Some(fname) = path.file_name().and_then(|s| s.to_str())
                    && let Some(ver) = parse_version_tuple(fname)
                {
                    let exe = path.join("plugins").join("capture").join("ZaloCall.exe");
                    if exe.is_file() {
                        versioned.push((ver, exe));
                    }
                }
            }
        }
        let direct = base.join("plugins").join("capture").join("ZaloCall.exe");
        if direct.is_file() {
            fallbacks.push(direct);
        }
    }

    versioned.sort_by(|a, b| b.0.cmp(&a.0));
    versioned
        .into_iter()
        .map(|(_, p)| p)
        .chain(fallbacks)
        .next()
}

#[cfg(windows)]
fn discover_portable_voip_exe() -> Option<PathBuf> {
    let exe = std::env::current_exe().ok()?;
    let dir = exe.parent()?.join("voip");
    is_voip_runtime_complete(&dir).then(|| dir.join("ZaloCall.exe"))
}

#[cfg(windows)]
fn discover_private_voip_exe() -> Option<PathBuf> {
    let dir = zalo_store::paths::peek_voip_dir()?;
    is_voip_runtime_complete(&dir).then(|| dir.join("ZaloCall.exe"))
}

/// Ensures a private staged VoIP runtime is available when possible, syncing updates from official Zalo.
pub fn ensure_private_voip_runtime() -> Option<PathBuf> {
    #[cfg(not(windows))]
    {
        None
    }
    #[cfg(windows)]
    {
        use std::sync::OnceLock;
        static STAGE_LOCK: OnceLock<Mutex<()>> = OnceLock::new();

        let _guard = STAGE_LOCK
            .get_or_init(|| Mutex::new(()))
            .lock()
            .unwrap_or_else(|e| e.into_inner());

        if let Some(p) = discover_portable_voip_exe() {
            return Some(p);
        }

        let target_dir = zalo_store::paths::voip_dir().ok()?;
        let official_opt = discover_official_zalo_call_exe();

        if is_voip_runtime_complete(&target_dir) {
            if let Some(ref official_exe) = official_opt
                && let Some(official_dir) = official_exe.parent()
            {
                let src_ver = extract_zalo_version_from_path(official_exe);
                if voip_runtime_needs_refresh(&target_dir, official_exe, src_ver.as_deref()) {
                    match stage_private_voip_runtime_from_dir(
                        official_dir,
                        &target_dir,
                        src_ver.as_deref(),
                    ) {
                        Ok(p) => {
                            tracing::info!(path = %p.display(), "Refreshed private VoIP runtime");
                            return Some(p);
                        }
                        Err(err) => {
                            tracing::warn!(
                                error = %err,
                                "Failed to refresh private VoIP runtime; using existing staged copy"
                            );
                        }
                    }
                }
            }
            return Some(target_dir.join("ZaloCall.exe"));
        }

        if let Some(official_exe) = official_opt {
            if let Some(official_dir) = official_exe.parent() {
                let src_ver = extract_zalo_version_from_path(&official_exe);
                match stage_private_voip_runtime_from_dir(
                    official_dir,
                    &target_dir,
                    src_ver.as_deref(),
                ) {
                    Ok(p) => {
                        tracing::info!(path = %p.display(), "Staged private VoIP runtime");
                        return Some(p);
                    }
                    Err(err) => {
                        tracing::warn!(
                            error = %err,
                            official = %official_exe.display(),
                            "Failed to stage private VoIP runtime; falling back to official path"
                        );
                    }
                }
            }
            return Some(official_exe);
        }

        None
    }
}

/// Discovers an installed `ZaloCall.exe` across portable, private staged, and official Zalo directories.
pub fn discover_zalo_call_exe() -> Option<PathBuf> {
    #[cfg(windows)]
    {
        discover_portable_voip_exe()
            .or_else(discover_private_voip_exe)
            .or_else(discover_official_zalo_call_exe)
    }
    #[cfg(not(windows))]
    {
        None
    }
}

pub fn default_voip_dump_dir() -> Option<PathBuf> {
    zalo_store::paths::app_data_dir()
        .ok()
        .map(|d| d.join("voip_dumps"))
        .or_else(|| {
            std::env::var_os("LOCALAPPDATA")
                .filter(|v| !v.is_empty())
                .map(|local| PathBuf::from(local).join("ZaloRust").join("voip_dumps"))
        })
}

fn resolve_dump_dir(cfg: &VoipInitConfig) -> PathBuf {
    if let Some(dir) = cfg
        .dump_dir
        .as_ref()
        .filter(|p| !p.as_os_str().is_empty())
    {
        return dir.clone();
    }
    default_voip_dump_dir().unwrap_or_else(|| cfg.log_dir.join("voip_dumps"))
}

fn clean_opt_id(val: &Option<String>) -> Option<&str> {
    val.as_deref().map(str::trim).filter(|s| !s.is_empty())
}

fn strip_wasapi_prefix(val: &Option<String>) -> Option<&str> {
    clean_opt_id(val)
        .map(|s| s.strip_prefix("wasapi:").unwrap_or(s).trim())
        .filter(|s| !s.is_empty())
}

fn normalize_speaker_device_id(val: &Option<String>) -> Option<&str> {
    strip_wasapi_prefix(val)
}

fn resolve_mic_device_from_list(
    val: &Option<String>,
    devices: &[(u32, String)],
) -> Option<(String, bool)> {
    let stripped = strip_wasapi_prefix(val)?;
    if let Ok(winmm_id) = stripped.parse::<u32>() {
        devices
            .iter()
            .find(|(id, _)| *id == winmm_id)
            .map(|(_, name)| name.trim().to_string())
            .filter(|name| !name.is_empty())
            .map(|name| (name, true))
    } else {
        Some((stripped.to_string(), false))
    }
}

fn normalize_mic_device(val: &Option<String>) -> Option<(String, bool)> {
    let stripped = strip_wasapi_prefix(val)?;
    if stripped.parse::<u32>().is_ok() {
        let devices = crate::platform::media_win::list_audio_input_devices();
        resolve_mic_device_from_list(val, &devices)
    } else {
        Some((stripped.to_string(), false))
    }
}

fn build_audio_device_metadata(id: Option<&str>, name: Option<&str>) -> serde_json::Value {
    match id {
        Some(id) => serde_json::json!({
            "id": id,
            "name": name.unwrap_or(""),
            "guid": id,
        }),
        None => serde_json::json!({
            "id": "",
            "name": "",
            "guid": "",
        }),
    }
}

fn build_video_device_metadata(device: &Option<String>) -> serde_json::Value {
    match clean_opt_id(device) {
        Some(id) => serde_json::json!({
            "id": id,
            "name": id,
        }),
        None => serde_json::json!({
            "id": "",
            "name": "",
        }),
    }
}

fn collect_os_info() -> serde_json::Value {
    let arch = if cfg!(target_arch = "x86") {
        "ia32"
    } else if cfg!(target_arch = "aarch64") {
        "arm64"
    } else {
        "x64"
    };

    #[cfg(windows)]
    let (major, minor, build) = win_impl::windows_os_version().unwrap_or((10, 0, 0));
    #[cfg(not(windows))]
    let (major, minor, build) = (0u32, 0u32, 0u32);

    let release = format!("{major}.{minor}.{build}");
    serde_json::json!({
        "platform": if cfg!(windows) { "win32" } else { std::env::consts::OS },
        "arch": arch,
        "major": major,
        "minor": minor,
        "build": build,
        "release": release,
        "version": format!("{major}.{minor}.{build}"),
    })
}

pub fn build_init_payload(cfg: &VoipInitConfig) -> serde_json::Value {
    let call_log = cfg.log_dir.join("call.log");
    let zrtc_log = cfg.log_dir.join("zrtc.log");
    let dump_dir = resolve_dump_dir(cfg);
    let ui_lang = if cfg.language.trim().is_empty() {
        "vi"
    } else {
        cfg.language.trim()
    };
    let resolved_mic = normalize_mic_device(&cfg.audio_input_device);
    let mic_id = resolved_mic.as_ref().map(|(id, _)| id.as_str());
    let mic_name = resolved_mic
        .as_ref()
        .and_then(|(id, is_resolved)| is_resolved.then_some(id.as_str()));
    let speaker_id = normalize_speaker_device_id(&cfg.audio_output_device);
    let cam_id = clean_opt_id(&cfg.video_device);
    let aud_in_meta = build_audio_device_metadata(mic_id, mic_name);
    let aud_out_meta = build_audio_device_metadata(speaker_id, None);
    let vid_meta = build_video_device_metadata(&cfg.video_device);

    serde_json::json!({
        "type": "update",
        "command": "init",
        "data": {
            "local": {
                "id": cfg.uid,
                "avatar": cfg.avatar,
                "name": cfg.name,
            },
            "osInfo": collect_os_info(),
            "mainWindowId": cfg.uid,
            "logPath": call_log.to_string_lossy(),
            "zrtcLogPath": zrtc_log.to_string_lossy(),
            "dumpPath": dump_dir.to_string_lossy(),
            "clientVersion": if cfg.client_version == 0 { 697 } else { cfg.client_version },
            "language": ui_lang,
            "ui_language": ui_lang,
            "cal": cfg.cal,
            "mic_device_id": mic_id,
            "speaker_device_id": speaker_id,
            "cam_device_id": cam_id,
            "device": {
                "mic_device_id": mic_id,
                "speaker_device_id": speaker_id,
                "cam_device_id": cam_id,
                "defaultAudInputDevice": aud_in_meta,
                "defaultAudOutputDevice": aud_out_meta,
                "defaultVidDevice": vid_meta,
            },
            "timeoutMakeCall2ZRtp": 15000,
            "timeoutHandshake": 15000,
            "enablePreviewDeviceOutgoing": true,
            "enablePreviewDeviceIncall": true,
            "enableUnstableConnecting": true,
            "autoAudioInput": mic_id.is_none(),
            "autoAudioOutput": speaker_id.is_none(),
            "defaultAudInputDevice": aud_in_meta,
            "defaultAudOutputDevice": aud_out_meta,
            "defaultVidDevice": vid_meta,
            "otherAudInputDevice": [],
            "otherAudOutputDevice": [],
            "otherVidDevice": [],
        }
    })
}

fn normalize_id_field(obj: &mut serde_json::Map<String, serde_json::Value>, legacy_key: &str) {
    if let Some(legacy_val) = obj.remove(legacy_key) {
        let missing_id = obj
            .get("id")
            .and_then(|v| v.as_str())
            .is_none_or(|s| s.trim().is_empty());
        if !obj.contains_key("id") || missing_id {
            obj.insert("id".into(), legacy_val);
        }
    }
}

/// Builds a `makeCall` request payload conforming to `ZaloCall.exe` (`partner[].id`, `groupInfo.id`).
pub fn build_make_call_payload(
    partners: Vec<serde_json::Value>,
    call_type: VoipCallType,
    group_info: Option<serde_json::Value>,
) -> serde_json::Value {
    let normalized_partners: Vec<serde_json::Value> = partners
        .into_iter()
        .map(|mut entry| {
            if let Some(obj) = entry.as_object_mut() {
                normalize_id_field(obj, "uid");
                normalize_id_field(obj, "userId");
            }
            entry
        })
        .collect();

    let mut data = serde_json::json!({
        "partner": normalized_partners,
        "type": call_type as i32,
    });

    if let Some(mut info) = group_info
        && let Some(data_obj) = data.as_object_mut()
    {
        if let Some(group_obj) = info.as_object_mut() {
            normalize_id_field(group_obj, "groupId");
        }
        data_obj.insert("groupInfo".into(), info);
    }

    serde_json::json!({
        "type": "request",
        "command": "makeCall",
        "data": data,
    })
}

fn extract_non_empty_json_id(val: Option<&serde_json::Value>) -> Option<String> {
    match val {
        Some(serde_json::Value::String(s)) => {
            let trimmed = s.trim();
            (!trimmed.is_empty()).then(|| trimmed.to_string())
        }
        Some(serde_json::Value::Number(n)) => Some(n.to_string()),
        _ => None,
    }
}

fn normalize_callee_entry(entry: serde_json::Value) -> Option<serde_json::Value> {
    match entry {
        serde_json::Value::String(s) => {
            let trimmed = s.trim();
            (!trimmed.is_empty()).then(|| {
                serde_json::json!({
                    "userId": trimmed,
                    "avatar": "",
                })
            })
        }
        serde_json::Value::Number(n) => Some(serde_json::json!({
            "userId": n.to_string(),
            "avatar": "",
        })),
        serde_json::Value::Object(mut obj) => {
            let user_id = extract_non_empty_json_id(obj.get("userId"))
                .or_else(|| extract_non_empty_json_id(obj.get("uid")))
                .or_else(|| extract_non_empty_json_id(obj.get("id")))?;
            obj.remove("uid");
            obj.remove("id");
            obj.insert("userId".into(), serde_json::Value::String(user_id));
            let avatar = obj
                .get("avatar")
                .and_then(|v| v.as_str())
                .map(str::trim)
                .unwrap_or("")
                .to_string();
            obj.insert("avatar".into(), serde_json::Value::String(avatar));
            Some(serde_json::Value::Object(obj))
        }
        _ => None,
    }
}

/// Builds an IPC `"response"` frame aligned to `ZaloCall.exe` command & field names.
pub fn build_response_payload(command: &str, mut data: serde_json::Value) -> serde_json::Value {
    let canonical_cmd = match command {
        "res_alias_name" | "getAliasName" => "getAliasName",
        "res_server_time" | "serverTime" => "serverTime",
        "res_add_user" | "addUser" | "res_add_friend" | "addFriend" => "addUser",
        other => other,
    };

    if let Some(obj) = data.as_object_mut() {
        match canonical_cmd {
            "getAliasName" => {
                if !obj.contains_key("noisedId") {
                    if let Some(val) = obj.remove("uid").or_else(|| obj.remove("userId")) {
                        obj.insert("noisedId".into(), val);
                    }
                } else {
                    obj.remove("uid");
                    obj.remove("userId");
                }
            }
            "addUser" => {
                if !obj.contains_key("groupId") {
                    if let Some(gid) = obj.remove("gid") {
                        let normalized = extract_non_empty_json_id(Some(&gid)).unwrap_or_default();
                        obj.insert("groupId".into(), serde_json::Value::String(normalized));
                    } else {
                        obj.insert("groupId".into(), serde_json::Value::String(String::new()));
                    }
                } else if obj.get("groupId").is_some_and(serde_json::Value::is_null) {
                    obj.insert("groupId".into(), serde_json::Value::String(String::new()));
                }

                let normalized_entries: Vec<serde_json::Value> =
                    if let Some(serde_json::Value::Array(arr)) = obj.remove("calleeIds") {
                        arr.into_iter().filter_map(normalize_callee_entry).collect()
                    } else {
                        let avatar = obj
                            .remove("avatar")
                            .and_then(|v| v.as_str().map(str::trim).map(str::to_string))
                            .unwrap_or_default();
                        let uid = extract_non_empty_json_id(obj.get("userId"))
                            .or_else(|| extract_non_empty_json_id(obj.get("uid")));
                        obj.remove("uid");
                        obj.remove("userId");
                        uid.map(|id| {
                            serde_json::json!({
                                "userId": id,
                                "avatar": avatar,
                            })
                        })
                        .into_iter()
                        .collect()
                    };
                obj.insert(
                    "calleeIds".into(),
                    serde_json::Value::Array(normalized_entries),
                );
            }
            _ => {}
        }
    }

    serde_json::json!({
        "type": "response",
        "command": canonical_cmd,
        "data": data,
    })
}

fn parse_show_error_event(data: serde_json::Value) -> Option<VoipBridgeEvent> {
    let error = data
        .get("error")
        .or_else(|| data.get("code"))
        .or_else(|| data.get("message"))
        .or_else(|| data.get("msg"))
        .map(|v| match v {
            serde_json::Value::String(s) => s.trim().to_string(),
            other if !other.is_null() => other.to_string(),
            _ => String::new(),
        })
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "undefined_error".to_string());

    if error.eq_ignore_ascii_case("success") {
        return None;
    }

    Some(VoipBridgeEvent::ShowError { error, data })
}

fn parse_show_popup_event(data: serde_json::Value) -> VoipBridgeEvent {
    let header = data
        .get("header")
        .or_else(|| data.get("title"))
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .trim()
        .to_string();
    let content = data
        .get("content")
        .or_else(|| data.get("message"))
        .or_else(|| data.get("msg"))
        .or_else(|| data.get("body"))
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .trim()
        .to_string();
    VoipBridgeEvent::ShowPopup {
        header,
        content,
        data,
    }
}

pub fn parse_incoming_ipc_event(msg: &serde_json::Value) -> Option<VoipBridgeEvent> {
    let msg_type = msg.get("type").and_then(|v| v.as_str()).unwrap_or("");
    let command = msg
        .get("command")
        .or_else(|| msg.get("cmd"))
        .and_then(|v| v.as_str())
        .unwrap_or("");
    let data = msg
        .get("data")
        .cloned()
        .unwrap_or(serde_json::Value::Null);

    match msg_type {
        "update" => match command {
            "native-ready" => Some(VoipBridgeEvent::NativeReady),
            "callState" => {
                let state_str = data
                    .get("state")
                    .and_then(|v| v.as_str())
                    .unwrap_or("")
                    .trim();
                let in_call = state_str.eq_ignore_ascii_case("incall");
                Some(VoipBridgeEvent::CallStateChanged { in_call })
            }
            c if c.eq_ignore_ascii_case("showError") => parse_show_error_event(data),
            c if c.eq_ignore_ascii_case("showPopup") || c.eq_ignore_ascii_case("popup") => {
                Some(parse_show_popup_event(data))
            }
            _ => None,
        },
        "sendSignal" => {
            let cmd = msg
                .get("command")
                .or_else(|| msg.get("cmd"))
                .and_then(|v| v.as_i64())
                .or_else(|| command.parse::<i64>().ok())
                .and_then(|n| i32::try_from(n).ok())?;
            Some(VoipBridgeEvent::SendSignal { cmd, data })
        }
        "request" => match command {
            "getAliasName" => Some(VoipBridgeEvent::RequestAliasName { data }),
            "serverTime" => Some(VoipBridgeEvent::RequestServerTime { data }),
            "addUser" => Some(VoipBridgeEvent::RequestAddUser {
                is_friend: false,
                data,
            }),
            "addFriend" => Some(VoipBridgeEvent::RequestAddUser {
                is_friend: true,
                data,
            }),
            "uploadLog" => Some(VoipBridgeEvent::RequestUploadLog {
                is_group: false,
                data,
            }),
            "uploadLogGroup" => Some(VoipBridgeEvent::RequestUploadLog {
                is_group: true,
                data,
            }),
            "showNotification" => Some(VoipBridgeEvent::ShowNotification { data }),
            c if c.eq_ignore_ascii_case("showError") => parse_show_error_event(data),
            c if c.eq_ignore_ascii_case("showPopup") || c.eq_ignore_ascii_case("popup") => {
                Some(parse_show_popup_event(data))
            }
            c if c.eq_ignore_ascii_case("killMe") => Some(VoipBridgeEvent::KillMe),
            _ => None,
        },
        "response" => {
            if command.eq_ignore_ascii_case("show") || command.eq_ignore_ascii_case("showError") {
                parse_show_error_event(data)
            } else if command.eq_ignore_ascii_case("showPopup")
                || command.eq_ignore_ascii_case("popup")
            {
                Some(parse_show_popup_event(data))
            } else {
                None
            }
        }
        _ => {
            if command.eq_ignore_ascii_case("showError") {
                parse_show_error_event(data)
            } else if command.eq_ignore_ascii_case("showPopup")
                || command.eq_ignore_ascii_case("popup")
            {
                Some(parse_show_popup_event(data))
            } else {
                None
            }
        }
    }
}

enum WriterCmd {
    Frame(serde_json::Value),
    Shutdown,
}

struct BridgeQueueState {
    ready: bool,
    pending: VecDeque<serde_json::Value>,
}

struct BridgeInner {
    bridge_id: u64,
    stop_flag: Arc<AtomicBool>,
    send_connected: AtomicBool,
    queue: Mutex<BridgeQueueState>,
    out_tx: std::sync::mpsc::Sender<WriterCmd>,
    child: Arc<Mutex<Option<Child>>>,
    threads: Mutex<Vec<std::thread::JoinHandle<()>>>,
    #[cfg(windows)]
    stop_event: Option<Arc<win_impl::EventHandle>>,
}

impl BridgeInner {
    fn signal_stop_event(&self) {
        #[cfg(windows)]
        if let Some(ev) = &self.stop_event {
            ev.signal();
        }
    }

    fn enqueue_frame(&self, frame: serde_json::Value) {
        if self.stop_flag.load(Ordering::Acquire) {
            return;
        }
        let Ok(mut state) = self.queue.lock() else {
            return;
        };
        if state.ready {
            let _ = self.out_tx.send(WriterCmd::Frame(frame));
        } else {
            if state.pending.len() >= MAX_PENDING_PRE_READY {
                state.pending.pop_front();
            }
            state.pending.push_back(frame);
        }
    }

    fn on_native_ready(&self, init_payload: serde_json::Value) {
        let Ok(mut state) = self.queue.lock() else {
            return;
        };
        state.ready = true;
        let drained = std::mem::take(&mut state.pending);
        let _ = self.out_tx.send(WriterCmd::Frame(init_payload));
        for item in drained {
            let _ = self.out_tx.send(WriterCmd::Frame(item));
        }
    }
}

impl Drop for BridgeInner {
    fn drop(&mut self) {
        self.stop_flag.store(true, Ordering::Release);
        self.signal_stop_event();
        let _ = self.out_tx.send(WriterCmd::Shutdown);
        if let Ok(mut guard) = self.child.lock()
            && let Some(mut child) = guard.take()
        {
            if matches!(child.try_wait(), Ok(None)) {
                let _ = child.kill();
            }
            let _ = child.wait();
        }
    }
}

/// Manages an active `ZaloCall.exe` sidecar process over bidirectional AES-128-CBC Named Pipes.
#[derive(Clone)]
pub struct VoipBridge {
    inner: Arc<BridgeInner>,
}

impl VoipBridge {
    #[cfg(windows)]
    pub fn spawn(
        exe_path: &Path,
        cfg: VoipInitConfig,
    ) -> anyhow::Result<(Self, mpsc::UnboundedReceiver<VoipBridgeEvent>)> {
        win_impl::spawn_windows_bridge(exe_path, cfg)
    }

    #[cfg(not(windows))]
    pub fn spawn(
        _exe_path: &Path,
        _cfg: VoipInitConfig,
    ) -> anyhow::Result<(Self, mpsc::UnboundedReceiver<VoipBridgeEvent>)> {
        anyhow::bail!("ZaloCall sidecar is supported on Windows only");
    }

    pub fn bridge_id(&self) -> u64 {
        self.inner.bridge_id
    }

    pub fn is_alive(&self) -> bool {
        if self.inner.stop_flag.load(Ordering::Acquire) {
            return false;
        }
        let Ok(mut guard) = self.inner.child.lock() else {
            return false;
        };
        match guard.as_mut() {
            Some(child) => matches!(child.try_wait(), Ok(None)),
            None => false,
        }
    }

    pub fn send_frame(&self, frame: serde_json::Value) {
        self.inner.enqueue_frame(frame);
    }

    pub fn send_make_call(
        &self,
        partners: Vec<serde_json::Value>,
        call_type: VoipCallType,
        group_info: Option<serde_json::Value>,
    ) {
        self.send_frame(build_make_call_payload(partners, call_type, group_info));
    }

    pub fn send_control_event(&self, raw_voip_control: &serde_json::Value) {
        self.send_frame(serde_json::json!({
            "type": "control",
            "data": raw_voip_control,
        }));
    }

    pub fn send_recv_signal(&self, cmd: i32, data: serde_json::Value) {
        self.send_frame(serde_json::json!({
            "type": "recvSignal",
            "command": cmd,
            "data": data,
        }));
    }

    pub fn send_response(&self, command: &str, data: serde_json::Value) {
        self.send_frame(build_response_payload(command, data));
    }

    pub fn send_alias_name_response(&self, noised_id: &str, alias_name: &str) {
        self.send_response(
            "getAliasName",
            serde_json::json!({
                "noisedId": noised_id,
                "aliasName": alias_name,
            }),
        );
    }

    pub fn send_server_time_response(&self, timestamp_ms: i64) {
        self.send_response(
            "serverTime",
            serde_json::json!({
                "timestamp": timestamp_ms,
            }),
        );
    }

    pub fn send_add_user_entries_response(
        &self,
        group_id: Option<&str>,
        callee_entries: Vec<serde_json::Value>,
    ) {
        self.send_response(
            "addUser",
            serde_json::json!({
                "groupId": group_id.map(str::trim).unwrap_or(""),
                "calleeIds": callee_entries,
            }),
        );
    }

    pub fn send_add_user_response(
        &self,
        _is_friend: bool,
        group_id: &str,
        callee_ids: Vec<String>,
    ) {
        let entries: Vec<serde_json::Value> = callee_ids
            .into_iter()
            .filter_map(|uid| {
                let trimmed = uid.trim();
                (!trimmed.is_empty()).then(|| {
                    serde_json::json!({
                        "userId": trimmed,
                        "avatar": "",
                    })
                })
            })
            .collect();
        let gid = group_id.trim();
        self.send_add_user_entries_response((!gid.is_empty()).then_some(gid), entries);
    }

    pub fn send_end_call(&self) {
        self.send_frame(serde_json::json!({
            "type": "request",
            "command": "endCall",
            "data": {},
        }));
    }

    pub fn send_update_lang(&self, lang: &str) {
        self.send_frame(serde_json::json!({
            "type": "update",
            "command": "updateLang",
            "data": { "language": lang },
        }));
    }

    pub fn shutdown(&self) {
        let was_stopping = self.inner.stop_flag.swap(true, Ordering::AcqRel);
        let connected = self.inner.send_connected.load(Ordering::Acquire);
        if !was_stopping && connected {
            let _ = self.inner.out_tx.send(WriterCmd::Frame(serde_json::json!({
                "type": "request",
                "command": "KillMe",
                "data": {},
            })));
            let _ = self.inner.out_tx.send(WriterCmd::Frame(serde_json::json!({
                "type": "request",
                "command": "bye",
                "data": {},
            })));
        }
        let _ = self.inner.out_tx.send(WriterCmd::Shutdown);

        if !was_stopping && connected {
            let deadline = std::time::Instant::now() + std::time::Duration::from_millis(200);
            loop {
                let exited = if let Ok(mut guard) = self.inner.child.lock() {
                    match guard.as_mut() {
                        Some(child) => !matches!(child.try_wait(), Ok(None)),
                        None => true,
                    }
                } else {
                    true
                };
                if exited || std::time::Instant::now() >= deadline {
                    break;
                }
                std::thread::sleep(std::time::Duration::from_millis(15));
            }
        }

        self.inner.signal_stop_event();

        let cur_tid = std::thread::current().id();
        let handles = if let Ok(mut guard) = self.inner.threads.lock() {
            std::mem::take(&mut *guard)
        } else {
            Vec::new()
        };
        for handle in handles {
            if handle.thread().id() != cur_tid {
                let _ = handle.join();
            }
        }

        if let Ok(mut guard) = self.inner.child.lock()
            && let Some(mut child) = guard.take()
        {
            if matches!(child.try_wait(), Ok(None)) {
                let _ = child.kill();
            }
            let _ = child.wait();
        }
    }
}

impl Drop for VoipBridge {
    fn drop(&mut self) {
        if Arc::strong_count(&self.inner) == 1 {
            self.shutdown();
        }
    }
}

#[cfg(windows)]
mod win_impl {
    use super::*;
    use std::os::windows::ffi::OsStrExt;
    use std::process::Command;
    use windows::Win32::Foundation::{
        CloseHandle, ERROR_BROKEN_PIPE, ERROR_IO_PENDING, ERROR_OPERATION_ABORTED,
        ERROR_PIPE_CONNECTED, HANDLE, INVALID_HANDLE_VALUE, WAIT_EVENT, WAIT_OBJECT_0,
        WAIT_TIMEOUT,
    };
    use windows::Win32::Storage::FileSystem::{
        FILE_FLAG_OVERLAPPED, PIPE_ACCESS_DUPLEX, ReadFile, WriteFile,
    };
    use windows::Win32::System::IO::{CancelIoEx, GetOverlappedResult, OVERLAPPED};
    use windows::Win32::System::LibraryLoader::{GetModuleHandleW, GetProcAddress};
    use windows::Win32::System::Pipes::{
        ConnectNamedPipe, CreateNamedPipeW, DisconnectNamedPipe, PIPE_READMODE_BYTE,
        PIPE_TYPE_BYTE, PIPE_UNLIMITED_INSTANCES, PIPE_WAIT,
    };
    use windows::Win32::System::Threading::{
        CreateEventW, INFINITE, ResetEvent, SetEvent, WaitForMultipleObjects,
    };
    use windows::core::{PCWSTR, s, w};

    #[repr(C)]
    struct RtlOsVersionInfoW {
        dw_os_version_info_size: u32,
        dw_major_version: u32,
        dw_minor_version: u32,
        dw_build_number: u32,
        dw_platform_id: u32,
        sz_csd_version: [u16; 128],
    }

    pub(super) fn windows_os_version() -> Option<(u32, u32, u32)> {
        type RtlGetVersionFn = unsafe extern "system" fn(*mut RtlOsVersionInfoW) -> i32;
        let ntdll = unsafe { GetModuleHandleW(w!("ntdll.dll")) }.ok()?;
        let proc_fn = unsafe { GetProcAddress(ntdll, s!("RtlGetVersion")) }?;
        let rtl_get_version: RtlGetVersionFn =
            unsafe { std::mem::transmute::<unsafe extern "system" fn() -> isize, RtlGetVersionFn>(proc_fn) };
        let mut info = RtlOsVersionInfoW {
            dw_os_version_info_size: u32::try_from(std::mem::size_of::<RtlOsVersionInfoW>()).ok()?,
            dw_major_version: 0,
            dw_minor_version: 0,
            dw_build_number: 0,
            dw_platform_id: 0,
            sz_csd_version: [0u16; 128],
        };
        let status = unsafe { rtl_get_version(&mut info) };
        if status == 0 {
            Some((
                info.dw_major_version,
                info.dw_minor_version,
                info.dw_build_number,
            ))
        } else {
            None
        }
    }

    #[derive(Debug)]
    pub(super) struct EventHandle(HANDLE);

    unsafe impl Send for EventHandle {}
    unsafe impl Sync for EventHandle {}

    impl EventHandle {
        pub(super) fn new_manual_reset(initial_state: bool) -> anyhow::Result<Self> {
            let handle = unsafe { CreateEventW(None, true, initial_state, PCWSTR::null()) }?;
            if handle.is_invalid() {
                anyhow::bail!("CreateEventW failed: {}", std::io::Error::last_os_error());
            }
            Ok(Self(handle))
        }

        pub(super) fn signal(&self) {
            unsafe {
                let _ = SetEvent(self.0);
            }
        }

        pub(super) fn reset(&self) -> anyhow::Result<()> {
            unsafe { ResetEvent(self.0) }?;
            Ok(())
        }

        pub(super) fn raw(&self) -> HANDLE {
            self.0
        }
    }

    impl Drop for EventHandle {
        fn drop(&mut self) {
            unsafe {
                let _ = CloseHandle(self.0);
            }
        }
    }

    const PIPE_CONNECT_POLL_MS: u32 = 250;
    const PIPE_CONNECT_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(15);

    pub(super) struct PipeHandle(pub(super) HANDLE);

    unsafe impl Send for PipeHandle {}

    impl Drop for PipeHandle {
        fn drop(&mut self) {
            unsafe {
                let _ = CancelIoEx(self.0, None);
                let _ = DisconnectNamedPipe(self.0);
                let _ = CloseHandle(self.0);
            }
        }
    }

    fn win32_err_code(err: &windows::core::Error) -> u32 {
        err.code().0 as u32 & 0xFFFF
    }

    pub(super) fn create_byte_duplex_pipe(name: &str) -> anyhow::Result<PipeHandle> {
        let wide: Vec<u16> = std::ffi::OsStr::new(name)
            .encode_wide()
            .chain(std::iter::once(0))
            .collect();
        let handle = unsafe {
            CreateNamedPipeW(
                PCWSTR(wide.as_ptr()),
                PIPE_ACCESS_DUPLEX | FILE_FLAG_OVERLAPPED,
                PIPE_TYPE_BYTE | PIPE_READMODE_BYTE | PIPE_WAIT,
                PIPE_UNLIMITED_INSTANCES,
                65_536,
                65_536,
                0,
                None,
            )
        };
        if handle == INVALID_HANDLE_VALUE || handle.is_invalid() {
            anyhow::bail!(
                "CreateNamedPipeW({name}) failed: {}",
                std::io::Error::last_os_error()
            );
        }
        Ok(PipeHandle(handle))
    }

    fn cancel_and_drain_overlapped(pipe: HANDLE, ov: &OVERLAPPED) {
        unsafe {
            let _ = CancelIoEx(pipe, Some(ov));
            let mut transferred = 0u32;
            let _ = GetOverlappedResult(pipe, ov, &mut transferred, true);
        }
    }

    fn get_overlapped_bytes(pipe: HANDLE, ov: &OVERLAPPED) -> anyhow::Result<Option<u32>> {
        let mut transferred = 0u32;
        match unsafe { GetOverlappedResult(pipe, ov, &mut transferred, false) } {
            Ok(()) => Ok(Some(transferred)),
            Err(err) => {
                let code = win32_err_code(&err);
                if code == ERROR_BROKEN_PIPE.0 || code == ERROR_OPERATION_ABORTED.0 {
                    Ok(None)
                } else {
                    Err(err.into())
                }
            }
        }
    }

    pub(super) fn connect_pipe_overlapped(
        pipe: &PipeHandle,
        io_event: &EventHandle,
        stop_event: &EventHandle,
        stop_flag: Option<&AtomicBool>,
        child: Option<&Mutex<Option<Child>>>,
    ) -> anyhow::Result<bool> {
        connect_pipe_overlapped_with_timeout(
            pipe,
            io_event,
            stop_event,
            stop_flag,
            child,
            PIPE_CONNECT_TIMEOUT,
        )
    }

    pub(super) fn connect_pipe_overlapped_with_timeout(
        pipe: &PipeHandle,
        io_event: &EventHandle,
        stop_event: &EventHandle,
        stop_flag: Option<&AtomicBool>,
        child: Option<&Mutex<Option<Child>>>,
        timeout: std::time::Duration,
    ) -> anyhow::Result<bool> {
        if stop_flag.is_some_and(|f| f.load(Ordering::Acquire)) {
            return Ok(false);
        }
        io_event.reset()?;
        let mut ov = OVERLAPPED {
            hEvent: io_event.raw(),
            ..Default::default()
        };
        let res = unsafe { ConnectNamedPipe(pipe.0, Some(&mut ov)) };
        match res {
            Ok(()) => return Ok(true),
            Err(err) => {
                let code = win32_err_code(&err);
                if code == ERROR_PIPE_CONNECTED.0 {
                    return Ok(true);
                }
                if code != ERROR_IO_PENDING.0 {
                    return Err(err.into());
                }
            }
        }

        let handles = [stop_event.raw(), io_event.raw()];
        let deadline = std::time::Instant::now() + timeout;
        loop {
            let now = std::time::Instant::now();
            let remaining_ms = deadline
                .saturating_duration_since(now)
                .as_millis()
                .min(u128::from(PIPE_CONNECT_POLL_MS)) as u32;
            let wait_ms = remaining_ms.max(1);
            let wait = unsafe { WaitForMultipleObjects(&handles, false, wait_ms) };
            if wait == WAIT_OBJECT_0 {
                cancel_and_drain_overlapped(pipe.0, &ov);
                return Ok(false);
            }
            if wait == WAIT_EVENT(WAIT_OBJECT_0.0 + 1) {
                let mut transferred = 0u32;
                unsafe { GetOverlappedResult(pipe.0, &ov, &mut transferred, false) }?;
                return Ok(true);
            }
            if wait == WAIT_TIMEOUT {
                if stop_flag.is_some_and(|f| f.load(Ordering::Acquire)) {
                    cancel_and_drain_overlapped(pipe.0, &ov);
                    return Ok(false);
                }
                if let Some(child_mutex) = child
                    && let Ok(mut guard) = child_mutex.lock()
                    && let Some(c) = guard.as_mut()
                {
                    match c.try_wait() {
                        Ok(Some(status)) => {
                            cancel_and_drain_overlapped(pipe.0, &ov);
                            anyhow::bail!("ZaloCall exited before pipe connect ({status})");
                        }
                        Ok(None) => {}
                        Err(err) => {
                            cancel_and_drain_overlapped(pipe.0, &ov);
                            anyhow::bail!(
                                "Failed to poll ZaloCall process during pipe connect: {err}"
                            );
                        }
                    }
                }
                if std::time::Instant::now() >= deadline {
                    cancel_and_drain_overlapped(pipe.0, &ov);
                    anyhow::bail!(
                        "Timed out waiting {}s for ZaloCall pipe connect",
                        timeout.as_secs()
                    );
                }
                continue;
            }
            cancel_and_drain_overlapped(pipe.0, &ov);
            anyhow::bail!("WaitForMultipleObjects failed in ConnectNamedPipe");
        }
    }

    fn read_pipe_overlapped(
        pipe: &PipeHandle,
        buf: &mut [u8],
        io_event: &EventHandle,
        stop_event: &EventHandle,
    ) -> anyhow::Result<Option<usize>> {
        io_event.reset()?;
        let mut ov = OVERLAPPED {
            hEvent: io_event.raw(),
            ..Default::default()
        };
        let res = unsafe { ReadFile(pipe.0, Some(buf), None, Some(&mut ov)) };
        match res {
            Ok(()) => {
                return Ok(get_overlapped_bytes(pipe.0, &ov)?
                    .and_then(|n| (n > 0).then_some(n as usize)));
            }
            Err(err) => {
                let code = win32_err_code(&err);
                if code == ERROR_BROKEN_PIPE.0 || code == ERROR_OPERATION_ABORTED.0 {
                    return Ok(None);
                }
                if code != ERROR_IO_PENDING.0 {
                    return Err(err.into());
                }
            }
        }

        let handles = [stop_event.raw(), io_event.raw()];
        let wait = unsafe { WaitForMultipleObjects(&handles, false, INFINITE) };
        if wait == WAIT_OBJECT_0 {
            cancel_and_drain_overlapped(pipe.0, &ov);
            return Ok(None);
        }
        if wait == WAIT_EVENT(WAIT_OBJECT_0.0 + 1) {
            return Ok(get_overlapped_bytes(pipe.0, &ov)?
                .and_then(|n| (n > 0).then_some(n as usize)));
        }
        cancel_and_drain_overlapped(pipe.0, &ov);
        anyhow::bail!("WaitForMultipleObjects failed in ReadFile");
    }

    fn write_pipe_overlapped(
        pipe: &PipeHandle,
        data: &[u8],
        io_event: &EventHandle,
        stop_event: &EventHandle,
    ) -> anyhow::Result<bool> {
        let mut offset = 0usize;
        while offset < data.len() {
            io_event.reset()?;
            let mut ov = OVERLAPPED {
                hEvent: io_event.raw(),
                ..Default::default()
            };
            let res = unsafe { WriteFile(pipe.0, Some(&data[offset..]), None, Some(&mut ov)) };
            let step_written = match res {
                Ok(()) => match get_overlapped_bytes(pipe.0, &ov)? {
                    Some(n) => n,
                    None => return Ok(false),
                },
                Err(err) => {
                    let code = win32_err_code(&err);
                    if code == ERROR_BROKEN_PIPE.0 || code == ERROR_OPERATION_ABORTED.0 {
                        return Ok(false);
                    }
                    if code != ERROR_IO_PENDING.0 {
                        return Err(err.into());
                    }
                    let handles = [stop_event.raw(), io_event.raw()];
                    let wait = unsafe { WaitForMultipleObjects(&handles, false, INFINITE) };
                    if wait == WAIT_OBJECT_0 {
                        cancel_and_drain_overlapped(pipe.0, &ov);
                        return Ok(false);
                    }
                    if wait == WAIT_EVENT(WAIT_OBJECT_0.0 + 1) {
                        match get_overlapped_bytes(pipe.0, &ov)? {
                            Some(n) => n,
                            None => return Ok(false),
                        }
                    } else {
                        cancel_and_drain_overlapped(pipe.0, &ov);
                        anyhow::bail!("WaitForMultipleObjects failed in WriteFile");
                    }
                }
            };
            if step_written == 0 {
                return Ok(false);
            }
            offset += step_written as usize;
        }
        Ok(true)
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) fn spawn_pipe_workers(
        inner: &Arc<BridgeInner>,
        recv_pipe: PipeHandle,
        send_pipe: PipeHandle,
        stop_event: Arc<EventHandle>,
        ev_tx: mpsc::UnboundedSender<VoipBridgeEvent>,
        out_rx: std::sync::mpsc::Receiver<WriterCmd>,
        cfg: VoipInitConfig,
        seq: u64,
    ) -> anyhow::Result<()> {
        let inner_reader: Weak<BridgeInner> = Arc::downgrade(inner);
        let stop_event_reader = Arc::clone(&stop_event);
        let stop_flag_reader = Arc::clone(&inner.stop_flag);
        let child_reader = Arc::clone(&inner.child);
        let cfg_clone = cfg;
        let ev_tx_reader = ev_tx.clone();
        let reader_handle = std::thread::Builder::new()
            .name(format!("zcall-pipe-recv-{seq}"))
            .spawn(move || {
                let Ok(io_event) = EventHandle::new_manual_reset(false) else {
                    if let Some(strong) = inner_reader.upgrade() {
                        strong.stop_flag.store(true, Ordering::Release);
                        let _ = strong.out_tx.send(WriterCmd::Shutdown);
                    } else {
                        stop_flag_reader.store(true, Ordering::Release);
                    }
                    stop_event_reader.signal();
                    let _ = ev_tx_reader.send(VoipBridgeEvent::Exited(
                        "Failed to create pipe read event".into(),
                    ));
                    return;
                };
                match connect_pipe_overlapped(
                    &recv_pipe,
                    &io_event,
                    &stop_event_reader,
                    Some(stop_flag_reader.as_ref()),
                    Some(child_reader.as_ref()),
                ) {
                    Ok(true) => {}
                    Ok(false) => {
                        if let Some(strong) = inner_reader.upgrade() {
                            strong.stop_flag.store(true, Ordering::Release);
                            let _ = strong.out_tx.send(WriterCmd::Shutdown);
                        } else {
                            stop_flag_reader.store(true, Ordering::Release);
                        }
                        stop_event_reader.signal();
                        let _ = ev_tx_reader.send(VoipBridgeEvent::Exited(
                            "ZaloCall bridge stopped before connect".into(),
                        ));
                        return;
                    }
                    Err(err) => {
                        if let Some(strong) = inner_reader.upgrade() {
                            strong.stop_flag.store(true, Ordering::Release);
                            let _ = strong.out_tx.send(WriterCmd::Shutdown);
                        } else {
                            stop_flag_reader.store(true, Ordering::Release);
                        }
                        stop_event_reader.signal();
                        let _ = ev_tx_reader.send(VoipBridgeEvent::Exited(err.to_string()));
                        return;
                    }
                }

                let mut stream_buf = Vec::with_capacity(8192);
                let mut chunk = [0u8; 8192];
                loop {
                    let Some(strong) = inner_reader.upgrade() else {
                        break;
                    };
                    if strong.stop_flag.load(Ordering::Acquire) {
                        break;
                    }
                    drop(strong);

                    let bytes_read =
                        match read_pipe_overlapped(&recv_pipe, &mut chunk, &io_event, &stop_event_reader) {
                            Ok(Some(n)) => n,
                            Ok(None) => break,
                            Err(err) => {
                                tracing::debug!(error = %err, "ZaloCall pipe read error");
                                break;
                            }
                        };

                    stream_buf.extend_from_slice(&chunk[..bytes_read]);
                    for raw_frame in split_zcall_ipc_stream(&mut stream_buf) {
                        match decode_zcall_ipc_frame(&raw_frame) {
                            Ok(msg) => {
                                if let Some(ev) = parse_incoming_ipc_event(&msg) {
                                    if matches!(ev, VoipBridgeEvent::NativeReady)
                                        && let Some(strong) = inner_reader.upgrade()
                                    {
                                        strong.on_native_ready(build_init_payload(&cfg_clone));
                                    }
                                    let _ = ev_tx_reader.send(ev);
                                }
                            }
                            Err(err) => {
                                tracing::debug!(error = %err, "Ignoring invalid ZaloCall IPC frame");
                            }
                        }
                    }
                }
                if let Some(strong) = inner_reader.upgrade() {
                    strong.stop_flag.store(true, Ordering::Release);
                    let _ = strong.out_tx.send(WriterCmd::Shutdown);
                }
                stop_event_reader.signal();
                let _ = ev_tx_reader.send(VoipBridgeEvent::Exited("ZaloCall pipe closed".into()));
            })?;

        let inner_writer: Weak<BridgeInner> = Arc::downgrade(inner);
        let stop_event_writer = Arc::clone(&stop_event);
        let stop_flag_writer = Arc::clone(&inner.stop_flag);
        let child_writer = Arc::clone(&inner.child);
        let ev_tx_writer = ev_tx;
        let writer_handle = std::thread::Builder::new()
            .name(format!("zcall-pipe-send-{seq}"))
            .spawn(move || {
                let Ok(io_event) = EventHandle::new_manual_reset(false) else {
                    if let Some(strong) = inner_writer.upgrade() {
                        strong.stop_flag.store(true, Ordering::Release);
                    } else {
                        stop_flag_writer.store(true, Ordering::Release);
                    }
                    stop_event_writer.signal();
                    let _ = ev_tx_writer.send(VoipBridgeEvent::Exited(
                        "Failed to create pipe write event".into(),
                    ));
                    return;
                };
                match connect_pipe_overlapped(
                    &send_pipe,
                    &io_event,
                    &stop_event_writer,
                    Some(stop_flag_writer.as_ref()),
                    Some(child_writer.as_ref()),
                ) {
                    Ok(true) => {
                        if let Some(strong) = inner_writer.upgrade() {
                            strong.send_connected.store(true, Ordering::Release);
                        }
                    }
                    Ok(false) => {
                        if let Some(strong) = inner_writer.upgrade() {
                            strong.stop_flag.store(true, Ordering::Release);
                        } else {
                            stop_flag_writer.store(true, Ordering::Release);
                        }
                        stop_event_writer.signal();
                        return;
                    }
                    Err(err) => {
                        if let Some(strong) = inner_writer.upgrade() {
                            strong.stop_flag.store(true, Ordering::Release);
                        } else {
                            stop_flag_writer.store(true, Ordering::Release);
                        }
                        stop_event_writer.signal();
                        let _ = ev_tx_writer.send(VoipBridgeEvent::Exited(err.to_string()));
                        return;
                    }
                }

                while let Ok(cmd) = out_rx.recv() {
                    match cmd {
                        WriterCmd::Shutdown => break,
                        WriterCmd::Frame(frame) => {
                            if let Ok(encoded) = encode_zcall_ipc_frame(&frame) {
                                match write_pipe_overlapped(
                                    &send_pipe,
                                    &encoded,
                                    &io_event,
                                    &stop_event_writer,
                                ) {
                                    Ok(true) => {}
                                    Ok(false) | Err(_) => {
                                        if let Some(strong) = inner_writer.upgrade() {
                                            strong.stop_flag.store(true, Ordering::Release);
                                        }
                                        stop_event_writer.signal();
                                        return;
                                    }
                                }
                            }
                        }
                    }
                }
            })?;

        if let Ok(mut guard) = inner.threads.lock() {
            guard.push(reader_handle);
            guard.push(writer_handle);
        }

        Ok(())
    }

    pub(super) fn spawn_windows_bridge(
        exe_path: &Path,
        cfg: VoipInitConfig,
    ) -> anyhow::Result<(VoipBridge, mpsc::UnboundedReceiver<VoipBridgeEvent>)> {
        if !exe_path.is_file() {
            anyhow::bail!("Không tìm thấy tệp thực thi cuộc gọi: {}", exe_path.display());
        }
        let seq = PIPE_SEQ.fetch_add(1, Ordering::Relaxed);
        let pid = std::process::id();
        let recv_pipe_name = format!(r"\\.\pipe\PipeZaloRustCallRecv_{pid}_{seq}");
        let send_pipe_name = format!(r"\\.\pipe\PipeZaloRustCallSend_{pid}_{seq}");

        let recv_pipe = create_byte_duplex_pipe(&recv_pipe_name)?;
        let send_pipe = create_byte_duplex_pipe(&send_pipe_name)?;
        let stop_event = Arc::new(EventHandle::new_manual_reset(false)?);

        let work_dir = exe_path
            .parent()
            .filter(|p| !p.as_os_str().is_empty())
            .unwrap_or_else(|| Path::new("."));
        let _ = std::fs::create_dir_all(&cfg.log_dir);
        let dump_dir = resolve_dump_dir(&cfg);
        let _ = std::fs::create_dir_all(&dump_dir);

        let child = Command::new(exe_path)
            .arg(&recv_pipe_name)
            .arg(&send_pipe_name)
            .current_dir(work_dir)
            .spawn()?;

        let (ev_tx, ev_rx) = mpsc::unbounded_channel();
        let (out_tx, out_rx) = std::sync::mpsc::channel::<WriterCmd>();
        let inner = Arc::new(BridgeInner {
            bridge_id: BRIDGE_ID_SEQ.fetch_add(1, Ordering::Relaxed),
            stop_flag: Arc::new(AtomicBool::new(false)),
            send_connected: AtomicBool::new(false),
            queue: Mutex::new(BridgeQueueState {
                ready: false,
                pending: VecDeque::new(),
            }),
            out_tx,
            child: Arc::new(Mutex::new(Some(child))),
            threads: Mutex::new(Vec::new()),
            stop_event: Some(Arc::clone(&stop_event)),
        });

        spawn_pipe_workers(
            &inner,
            recv_pipe,
            send_pipe,
            stop_event,
            ev_tx,
            out_rx,
            cfg,
            seq,
        )?;

        Ok((VoipBridge { inner }, ev_rx))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn new_test_bridge_with_rx(
        connected: bool,
    ) -> (VoipBridge, std::sync::mpsc::Receiver<WriterCmd>, Weak<BridgeInner>) {
        let (out_tx, out_rx) = std::sync::mpsc::channel::<WriterCmd>();
        #[cfg(windows)]
        let stop_event = Some(Arc::new(win_impl::EventHandle::new_manual_reset(false).unwrap()));
        let inner = Arc::new(BridgeInner {
            bridge_id: BRIDGE_ID_SEQ.fetch_add(1, Ordering::Relaxed),
            stop_flag: Arc::new(AtomicBool::new(false)),
            send_connected: AtomicBool::new(connected),
            queue: Mutex::new(BridgeQueueState {
                ready: false,
                pending: VecDeque::new(),
            }),
            out_tx,
            child: Arc::new(Mutex::new(None)),
            threads: Mutex::new(Vec::new()),
            #[cfg(windows)]
            stop_event,
        });
        let weak = Arc::downgrade(&inner);
        (VoipBridge { inner }, out_rx, weak)
    }

    #[test]
    fn semver_dir_ordering_picks_highest_version() {
        let v_hi = parse_version_tuple("Zalo-26.11.12").unwrap();
        let v_mid = parse_version_tuple("Zalo-26.11.10").unwrap();
        let v_lo = parse_version_tuple("Zalo-26.9.10").unwrap();
        assert!(v_hi > v_mid);
        assert!(v_mid > v_lo);
        assert!(parse_version_tuple("resources").is_none());
    }

    #[test]
    fn weak_reference_break_and_drop_cleanup_avoids_arc_leak() {
        let (bridge, out_rx, weak) = new_test_bridge_with_rx(true);
        let weak_thread = weak.clone();
        let handle = std::thread::spawn(move || {
            while let Some(strong) = weak_thread.upgrade() {
                if strong.stop_flag.load(Ordering::Acquire) {
                    break;
                }
                drop(strong);
                std::thread::sleep(std::time::Duration::from_millis(5));
            }
        });
        if let Ok(mut guard) = bridge.inner.threads.lock() {
            guard.push(handle);
        }

        let clone = bridge.clone();
        assert_eq!(Arc::strong_count(&bridge.inner), 2);
        drop(clone);
        assert_eq!(Arc::strong_count(&bridge.inner), 1);

        drop(bridge);
        assert!(weak.upgrade().is_none());

        let mut cmds = Vec::new();
        while let Ok(cmd) = out_rx.try_recv() {
            if let WriterCmd::Frame(v) = cmd {
                cmds.push(v);
            }
        }
        assert!(
            cmds.iter()
                .any(|v| v["type"] == "request" && v["command"] == "KillMe")
        );
    }

    #[test]
    fn single_mutex_ready_and_pending_preserves_fifo_ordering() {
        let (bridge, out_rx, _weak) = new_test_bridge_with_rx(true);

        bridge.send_frame(serde_json::json!({"seq": 1}));
        bridge.send_frame(serde_json::json!({"seq": 2}));
        bridge.send_frame(serde_json::json!({"seq": 3}));

        // Before native-ready, nothing is pushed to out_rx yet.
        assert!(out_rx.try_recv().is_err());

        bridge
            .inner
            .on_native_ready(serde_json::json!({"type": "update", "command": "init"}));

        bridge.send_frame(serde_json::json!({"seq": 4}));

        let mut received = Vec::new();
        while let Ok(cmd) = out_rx.try_recv() {
            if let WriterCmd::Frame(v) = cmd {
                received.push(v);
            }
        }

        assert_eq!(received.len(), 5);
        assert_eq!(received[0]["command"], "init");
        assert_eq!(received[1]["seq"], 1);
        assert_eq!(received[2]["seq"], 2);
        assert_eq!(received[3]["seq"], 3);
        assert_eq!(received[4]["seq"], 4);
    }

    #[test]
    fn build_init_payload_matches_zcall_spec() {
        let mut cfg = VoipInitConfig {
            uid: "10001".into(),
            name: "Tester".into(),
            avatar: "https://ava.jpg".into(),
            client_version: 697,
            language: "en".into(),
            log_dir: PathBuf::from(r"C:\Temp\logs"),
            dump_dir: Some(PathBuf::from(r"C:\Temp\voip_dumps")),
            audio_input_device: Some("mic-1".into()),
            audio_output_device: Some("spk-1".into()),
            video_device: Some("cam-1".into()),
            cal: VoipCalConfig {
                aec: true,
                ns: false,
                agc: true,
                noise_gate: true,
            },
        };
        let payload = build_init_payload(&cfg);
        assert_eq!(payload["type"], "update");
        assert_eq!(payload["command"], "init");
        assert_eq!(payload["data"]["local"]["id"], "10001");
        assert_eq!(payload["data"]["mainWindowId"], "10001");
        assert_eq!(payload["data"]["clientVersion"], 697);
        assert_eq!(payload["data"]["ui_language"], "en");
        assert_eq!(payload["data"]["language"], "en");
        assert_eq!(payload["data"]["dumpPath"], r"C:\Temp\voip_dumps");
        assert_eq!(payload["data"]["mic_device_id"], "mic-1");
        assert_eq!(payload["data"]["speaker_device_id"], "spk-1");
        assert_eq!(payload["data"]["cam_device_id"], "cam-1");
        assert_eq!(payload["data"]["cal"]["aec"], true);
        assert_eq!(payload["data"]["cal"]["ns"], false);
        assert_eq!(payload["data"]["autoAudioInput"], false);
        assert_eq!(payload["data"]["autoAudioOutput"], false);
        assert_eq!(payload["data"]["defaultAudInputDevice"]["id"], "mic-1");
        assert_eq!(payload["data"]["defaultAudOutputDevice"]["id"], "spk-1");
        assert_eq!(payload["data"]["defaultVidDevice"]["id"], "cam-1");
        assert!(payload["data"]["osInfo"]["arch"].is_string());
        assert!(payload["data"]["osInfo"]["major"].is_u64());
        assert!(payload["data"]["osInfo"]["build"].is_u64());
        #[cfg(windows)]
        {
            assert_eq!(payload["data"]["osInfo"]["platform"], "win32");
            assert!(payload["data"]["osInfo"]["major"].as_u64().unwrap() >= 10);
        }

        // Fallback dumpPath when dump_dir is None
        cfg.dump_dir = None;
        cfg.audio_input_device = None;
        let fallback_payload = build_init_payload(&cfg);
        let dump_str = fallback_payload["data"]["dumpPath"].as_str().unwrap();
        assert!(dump_str.ends_with("voip_dumps"));
        assert_eq!(fallback_payload["data"]["autoAudioInput"], true);
        assert!(fallback_payload["data"]["mic_device_id"].is_null());
    }

    #[test]
    fn build_make_call_payload_uses_id_for_partners_and_group_info() {
        let payload = build_make_call_payload(
            vec![
                serde_json::json!({
                    "uid": "u-100",
                    "name": "Alice",
                    "avatar": "a.png",
                }),
                serde_json::json!({
                    "id": "u-200",
                    "name": "Bob",
                    "avatar": "b.png",
                }),
            ],
            VoipCallType::GroupVideo,
            Some(serde_json::json!({
                "groupId": "g-999",
                "name": "Team Call",
            })),
        );

        assert_eq!(payload["type"], "request");
        assert_eq!(payload["command"], "makeCall");
        assert_eq!(payload["data"]["type"], VoipCallType::GroupVideo as i32);
        assert_eq!(payload["data"]["partner"][0]["id"], "u-100");
        assert!(payload["data"]["partner"][0].get("uid").is_none());
        assert_eq!(payload["data"]["partner"][1]["id"], "u-200");
        assert_eq!(payload["data"]["groupInfo"]["id"], "g-999");
        assert!(payload["data"]["groupInfo"].get("groupId").is_none());
    }

    #[test]
    fn build_response_payload_aligns_zcall_commands_and_fields() {
        let alias = build_response_payload(
            "getAliasName",
            serde_json::json!({
                "noisedId": "n-1",
                "aliasName": "Minh",
            }),
        );
        assert_eq!(alias["type"], "response");
        assert_eq!(alias["command"], "getAliasName");
        assert_eq!(alias["data"]["noisedId"], "n-1");
        assert_eq!(alias["data"]["aliasName"], "Minh");

        let legacy_alias = build_response_payload(
            "res_alias_name",
            serde_json::json!({
                "uid": "u-1",
                "aliasName": "Lan",
            }),
        );
        assert_eq!(legacy_alias["command"], "getAliasName");
        assert_eq!(legacy_alias["data"]["noisedId"], "u-1");
        assert!(legacy_alias["data"].get("uid").is_none());

        let srv_time = build_response_payload(
            "serverTime",
            serde_json::json!({ "timestamp": 1_700_000_000_123i64 }),
        );
        assert_eq!(srv_time["command"], "serverTime");
        assert_eq!(srv_time["data"]["timestamp"], 1_700_000_000_123i64);

        let add_user = build_response_payload(
            "addUser",
            serde_json::json!({
                "groupId": "g-1",
                "calleeIds": ["u-2", "u-3"],
            }),
        );
        assert_eq!(add_user["command"], "addUser");
        assert_eq!(add_user["data"]["groupId"], "g-1");
        assert_eq!(
            add_user["data"]["calleeIds"],
            serde_json::json!([
                {"userId": "u-2", "avatar": ""},
                {"userId": "u-3", "avatar": ""}
            ])
        );

        let add_friend = build_response_payload(
            "addFriend",
            serde_json::json!({
                "groupId": "g-2",
                "calleeIds": [{"userId": "u-4", "avatar": "https://ava/4.jpg"}],
            }),
        );
        assert_eq!(add_friend["command"], "addUser");
        assert_eq!(add_friend["data"]["groupId"], "g-2");
        assert_eq!(
            add_friend["data"]["calleeIds"],
            serde_json::json!([{"userId": "u-4", "avatar": "https://ava/4.jpg"}])
        );

        let legacy_friend_single = build_response_payload(
            "res_add_friend",
            serde_json::json!({
                "uid": "u-5",
                "avatar": "https://ava/5.jpg",
            }),
        );
        assert_eq!(legacy_friend_single["command"], "addUser");
        assert_eq!(legacy_friend_single["data"]["groupId"], "");
        assert_eq!(
            legacy_friend_single["data"]["calleeIds"],
            serde_json::json!([{"userId": "u-5", "avatar": "https://ava/5.jpg"}])
        );
    }

    #[test]
    fn parse_incoming_ipc_events_maps_all_types() {
        assert!(matches!(
            parse_incoming_ipc_event(&serde_json::json!({
                "type": "update",
                "command": "native-ready"
            })),
            Some(VoipBridgeEvent::NativeReady)
        ));
        assert!(matches!(
            parse_incoming_ipc_event(&serde_json::json!({
                "type": "update",
                "command": "callState",
                "data": { "state": "incall" }
            })),
            Some(VoipBridgeEvent::CallStateChanged { in_call: true })
        ));
        assert!(matches!(
            parse_incoming_ipc_event(&serde_json::json!({
                "type": "sendSignal",
                "command": 401,
                "data": { "callId": "c1" }
            })),
            Some(VoipBridgeEvent::SendSignal { cmd: 401, .. })
        ));
        assert!(matches!(
            parse_incoming_ipc_event(&serde_json::json!({
                "type": "request",
                "command": "getAliasName",
                "data": { "noisedId": "n-1" }
            })),
            Some(VoipBridgeEvent::RequestAliasName { .. })
        ));
        assert!(matches!(
            parse_incoming_ipc_event(&serde_json::json!({
                "type": "request",
                "command": "serverTime",
                "data": {}
            })),
            Some(VoipBridgeEvent::RequestServerTime { .. })
        ));
        assert!(matches!(
            parse_incoming_ipc_event(&serde_json::json!({
                "type": "request",
                "command": "addUser",
                "data": { "groupId": "g-1" }
            })),
            Some(VoipBridgeEvent::RequestAddUser { is_friend: false, .. })
        ));
        assert!(matches!(
            parse_incoming_ipc_event(&serde_json::json!({
                "type": "request",
                "command": "addFriend",
                "data": { "groupId": "g-2" }
            })),
            Some(VoipBridgeEvent::RequestAddUser { is_friend: true, .. })
        ));
        assert!(matches!(
            parse_incoming_ipc_event(&serde_json::json!({
                "type": "request",
                "command": "killMe"
            })),
            Some(VoipBridgeEvent::KillMe)
        ));

        // ShowError via response/show
        match parse_incoming_ipc_event(&serde_json::json!({
            "type": "response",
            "command": "show",
            "data": { "error": "device_not_ready", "extendData": { "code": 4 } }
        })) {
            Some(VoipBridgeEvent::ShowError { error, data }) => {
                assert_eq!(error, "device_not_ready");
                assert_eq!(data["extendData"]["code"], 4);
            }
            other => panic!("Expected ShowError, got {other:?}"),
        }

        // response/show with "success" is not an error
        assert!(
            parse_incoming_ipc_event(&serde_json::json!({
                "type": "response",
                "command": "show",
                "data": { "error": "success" }
            }))
            .is_none()
        );

        // ShowError via cmd
        match parse_incoming_ipc_event(&serde_json::json!({
            "cmd": "ShowError",
            "data": { "error": "busy" }
        })) {
            Some(VoipBridgeEvent::ShowError { error, .. }) => assert_eq!(error, "busy"),
            other => panic!("Expected ShowError from cmd, got {other:?}"),
        }

        // ShowPopup via request/popup and cmd ShowPopup
        match parse_incoming_ipc_event(&serde_json::json!({
            "type": "request",
            "command": "popup",
            "data": { "header": "Notice", "content": "Mic muted" }
        })) {
            Some(VoipBridgeEvent::ShowPopup {
                header, content, ..
            }) => {
                assert_eq!(header, "Notice");
                assert_eq!(content, "Mic muted");
            }
            other => panic!("Expected ShowPopup, got {other:?}"),
        }

        match parse_incoming_ipc_event(&serde_json::json!({
            "cmd": "ShowPopup",
            "data": { "header": "Alert", "content": "Low bandwidth" }
        })) {
            Some(VoipBridgeEvent::ShowPopup {
                header, content, ..
            }) => {
                assert_eq!(header, "Alert");
                assert_eq!(content, "Low bandwidth");
            }
            other => panic!("Expected ShowPopup from cmd, got {other:?}"),
        }
    }

    #[cfg(windows)]
    #[test]
    fn overlapped_pipe_connect_exits_promptly_on_stop_event() {
        let seq = PIPE_SEQ.fetch_add(1, Ordering::Relaxed);
        let pipe_name = format!(r"\\.\pipe\ZaloRustTestOverlapped_{}_{}", std::process::id(), seq);
        let pipe = win_impl::create_byte_duplex_pipe(&pipe_name).unwrap();
        let stop_event = Arc::new(win_impl::EventHandle::new_manual_reset(false).unwrap());
        let stop_clone = Arc::clone(&stop_event);

        let started = std::time::Instant::now();
        let handle = std::thread::spawn(move || {
            let io_event = win_impl::EventHandle::new_manual_reset(false).unwrap();
            win_impl::connect_pipe_overlapped(&pipe, &io_event, &stop_clone, None, None).unwrap()
        });

        std::thread::sleep(std::time::Duration::from_millis(25));
        stop_event.signal();
        let connected = handle.join().unwrap();
        assert!(!connected);
        assert!(started.elapsed() < std::time::Duration::from_secs(2));
    }

    #[test]
    fn bridge_id_increments_monotonically_across_instances() {
        let (b1, _rx1, _w1) = new_test_bridge_with_rx(false);
        let (b2, _rx2, _w2) = new_test_bridge_with_rx(false);
        let (b3, _rx3, _w3) = new_test_bridge_with_rx(false);
        assert!(b1.bridge_id() > 0);
        assert!(b2.bridge_id() > b1.bridge_id());
        assert!(b3.bridge_id() > b2.bridge_id());
    }

    #[test]
    fn build_init_payload_normalizes_wasapi_and_winmm_devices() {
        let cfg = VoipInitConfig {
            uid: "10002".into(),
            name: "AudioTester".into(),
            avatar: String::new(),
            client_version: 697,
            language: "vi".into(),
            log_dir: PathBuf::from(r"C:\Temp\logs"),
            dump_dir: Some(PathBuf::from(r"C:\Temp\voip_dumps")),
            audio_input_device: Some("4294967295".into()),
            audio_output_device: Some("wasapi:{0.0.0.00000000}.{abc-123}".into()),
            video_device: Some("  HD Webcam C920  ".into()),
            cal: VoipCalConfig::from_dsp(false, true),
        };
        let payload = build_init_payload(&cfg);
        assert_eq!(
            payload["data"]["speaker_device_id"],
            "{0.0.0.00000000}.{abc-123}"
        );
        assert_eq!(
            payload["data"]["device"]["speaker_device_id"],
            "{0.0.0.00000000}.{abc-123}"
        );
        assert_eq!(
            payload["data"]["defaultAudOutputDevice"]["id"],
            "{0.0.0.00000000}.{abc-123}"
        );
        assert_eq!(
            payload["data"]["defaultAudOutputDevice"]["guid"],
            "{0.0.0.00000000}.{abc-123}"
        );
        assert_eq!(payload["data"]["defaultAudOutputDevice"]["name"], "");
        assert_eq!(payload["data"]["autoAudioOutput"], false);

        assert_eq!(payload["data"]["autoAudioInput"], true);
        assert!(payload["data"]["mic_device_id"].is_null());
        assert_eq!(payload["data"]["defaultAudInputDevice"]["id"], "");
        assert_eq!(payload["data"]["cam_device_id"], "HD Webcam C920");
        assert_eq!(payload["data"]["defaultVidDevice"]["id"], "HD Webcam C920");
        assert_eq!(payload["data"]["defaultVidDevice"]["name"], "HD Webcam C920");
        assert_eq!(payload["data"]["cal"]["aec"], true);
        assert_eq!(payload["data"]["cal"]["ns"], false);
        assert_eq!(payload["data"]["cal"]["agc"], true);
        assert_eq!(payload["data"]["cal"]["noise_gate"], false);
    }

    #[test]
    fn resolve_mic_device_from_list_handles_winmm_ids_and_names() {
        let devices = vec![
            (0_u32, "Microphone (Realtek Audio)".to_string()),
            (1_u32, "Headset Mic (USB)".to_string()),
        ];
        assert_eq!(
            resolve_mic_device_from_list(&Some("0".into()), &devices),
            Some(("Microphone (Realtek Audio)".to_string(), true))
        );
        assert_eq!(
            resolve_mic_device_from_list(&Some("wasapi:1".into()), &devices),
            Some(("Headset Mic (USB)".to_string(), true))
        );
        assert_eq!(
            resolve_mic_device_from_list(&Some("9".into()), &devices),
            None
        );
        assert_eq!(
            resolve_mic_device_from_list(&Some("Studio Mic".into()), &devices),
            Some(("Studio Mic".to_string(), false))
        );
        assert_eq!(
            resolve_mic_device_from_list(&Some("wasapi:{mic-guid-1}".into()), &devices),
            Some(("{mic-guid-1}".to_string(), false))
        );
        assert_eq!(
            resolve_mic_device_from_list(&Some("   ".into()), &devices),
            None
        );
    }

    #[test]
    fn voip_cal_config_from_dsp_maps_flags() {
        assert_eq!(VoipCalConfig::from_dsp(true, true), VoipCalConfig::default());
        assert_eq!(
            VoipCalConfig::from_dsp(false, false),
            VoipCalConfig {
                aec: true,
                ns: false,
                agc: false,
                noise_gate: false,
            }
        );
    }

    #[test]
    fn shutdown_when_already_stopping_still_wakes_writer() {
        let (bridge, out_rx, _weak) = new_test_bridge_with_rx(true);
        let writer_thread = std::thread::spawn(move || {
            while let Ok(cmd) = out_rx.recv() {
                if matches!(cmd, WriterCmd::Shutdown) {
                    break;
                }
            }
        });
        if let Ok(mut guard) = bridge.inner.threads.lock() {
            guard.push(writer_thread);
        }

        bridge.inner.stop_flag.store(true, Ordering::Release);
        let (done_tx, done_rx) = std::sync::mpsc::channel();
        let bridge_clone = bridge.clone();
        std::thread::spawn(move || {
            bridge_clone.shutdown();
            let _ = done_tx.send(());
        });
        done_rx
            .recv_timeout(std::time::Duration::from_secs(2))
            .expect("shutdown should wake writer even when stop_flag was already set");
    }

    #[cfg(windows)]
    #[test]
    fn connect_error_on_reader_or_writer_followed_by_shutdown_does_not_deadlock() {
        use std::os::windows::io::IntoRawHandle;
        use windows::Win32::Foundation::HANDLE;

        fn invalid_pipe_handle() -> win_impl::PipeHandle {
            let file = std::fs::File::open("NUL").unwrap();
            win_impl::PipeHandle(HANDLE(file.into_raw_handle()))
        }

        fn recv_exited_within(
            ev_rx: &mut mpsc::UnboundedReceiver<VoipBridgeEvent>,
            timeout: std::time::Duration,
        ) -> bool {
            let deadline = std::time::Instant::now() + timeout;
            while std::time::Instant::now() < deadline {
                while let Ok(ev) = ev_rx.try_recv() {
                    if matches!(ev, VoipBridgeEvent::Exited(_)) {
                        return true;
                    }
                }
                std::thread::sleep(std::time::Duration::from_millis(10));
            }
            false
        }

        for fail_writer in [false, true] {
            let seq = PIPE_SEQ.fetch_add(1, Ordering::Relaxed);
            let pid = std::process::id();
            let recv_pipe = if !fail_writer {
                invalid_pipe_handle()
            } else {
                let name = format!(r"\\.\pipe\ZaloRustTestErrRecv_{pid}_{seq}");
                win_impl::create_byte_duplex_pipe(&name).unwrap()
            };
            let send_pipe = if fail_writer {
                invalid_pipe_handle()
            } else {
                let name = format!(r"\\.\pipe\ZaloRustTestErrSend_{pid}_{seq}");
                win_impl::create_byte_duplex_pipe(&name).unwrap()
            };

            let stop_event = Arc::new(win_impl::EventHandle::new_manual_reset(false).unwrap());
            let (ev_tx, mut ev_rx) = mpsc::unbounded_channel();
            let (out_tx, out_rx) = std::sync::mpsc::channel::<WriterCmd>();
            let inner = Arc::new(BridgeInner {
                bridge_id: BRIDGE_ID_SEQ.fetch_add(1, Ordering::Relaxed),
                stop_flag: Arc::new(AtomicBool::new(false)),
                send_connected: AtomicBool::new(false),
                queue: Mutex::new(BridgeQueueState {
                    ready: false,
                    pending: VecDeque::new(),
                }),
                out_tx,
                child: Arc::new(Mutex::new(None)),
                threads: Mutex::new(Vec::new()),
                stop_event: Some(Arc::clone(&stop_event)),
            });
            let bridge = VoipBridge {
                inner: Arc::clone(&inner),
            };
            win_impl::spawn_pipe_workers(
                &inner,
                recv_pipe,
                send_pipe,
                stop_event,
                ev_tx,
                out_rx,
                VoipInitConfig::default(),
                seq,
            )
            .unwrap();

            assert!(
                recv_exited_within(&mut ev_rx, std::time::Duration::from_secs(3)),
                "expected VoipBridgeEvent::Exited when fail_writer={fail_writer}"
            );

            let (done_tx, done_rx) = std::sync::mpsc::channel();
            let bridge_clone = bridge.clone();
            std::thread::spawn(move || {
                bridge_clone.shutdown();
                let _ = done_tx.send(());
            });
            done_rx
                .recv_timeout(std::time::Duration::from_secs(3))
                .expect("shutdown after pipe connect error must not deadlock");
        }
    }

    #[cfg(windows)]
    #[test]
    fn overlapped_pipe_connect_aborts_when_child_exits_and_times_out() {
        let seq = PIPE_SEQ.fetch_add(1, Ordering::Relaxed);
        let pipe_name = format!(r"\\.\pipe\ZaloRustTestTimeout_{}_{}", std::process::id(), seq);
        let pipe = win_impl::create_byte_duplex_pipe(&pipe_name).unwrap();
        let stop_event = win_impl::EventHandle::new_manual_reset(false).unwrap();
        let io_event = win_impl::EventHandle::new_manual_reset(false).unwrap();

        let started_timeout = std::time::Instant::now();
        let timeout_res = win_impl::connect_pipe_overlapped_with_timeout(
            &pipe,
            &io_event,
            &stop_event,
            None,
            None,
            std::time::Duration::from_millis(60),
        );
        assert!(timeout_res.is_err());
        assert!(started_timeout.elapsed() < std::time::Duration::from_secs(2));

        let child = std::process::Command::new("cmd")
            .args(["/C", "exit", "1"])
            .spawn()
            .unwrap();
        let child_mutex = Mutex::new(Some(child));
        let started_child = std::time::Instant::now();
        let child_res = win_impl::connect_pipe_overlapped(
            &pipe,
            &io_event,
            &stop_event,
            None,
            Some(&child_mutex),
        );
        assert!(child_res.is_err());
        assert!(started_child.elapsed() < std::time::Duration::from_secs(3));
    }

    fn make_unique_temp_dir(label: &str) -> PathBuf {
        static TEST_DIR_SEQ: AtomicU64 = AtomicU64::new(1);
        let seq = TEST_DIR_SEQ.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!(
            "zalorust_voip_test_{label}_{}_{seq}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn voip_runtime_completeness_checks_all_core_files() {
        let dir = make_unique_temp_dir("complete");
        assert!(!is_voip_runtime_complete(&dir));

        for rel in &VOIP_CORE_REQUIRED_FILES[..VOIP_CORE_REQUIRED_FILES.len() - 1] {
            let p = join_rel_path(&dir, rel);
            std::fs::create_dir_all(p.parent().unwrap()).unwrap();
            std::fs::write(&p, b"test-core").unwrap();
        }
        assert!(!is_voip_runtime_complete(&dir));

        let last = join_rel_path(
            &dir,
            VOIP_CORE_REQUIRED_FILES[VOIP_CORE_REQUIRED_FILES.len() - 1],
        );
        std::fs::create_dir_all(last.parent().unwrap()).unwrap();
        std::fs::write(&last, b"test-qwindows").unwrap();
        assert!(is_voip_runtime_complete(&dir));

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn stage_private_voip_runtime_copies_manifest_and_detects_refresh() {
        let src_dir = make_unique_temp_dir("stage_src");
        let dst_dir = make_unique_temp_dir("stage_dst");

        assert!(stage_private_voip_runtime_from_dir(&src_dir, &dst_dir, Some("26.11.12")).is_err());

        for (idx, rel) in VOIP_RUNTIME_FILES.iter().enumerate() {
            let p = join_rel_path(&src_dir, rel);
            std::fs::create_dir_all(p.parent().unwrap()).unwrap();
            std::fs::write(&p, format!("file-{idx}-{rel}").as_bytes()).unwrap();
        }

        let staged_exe =
            stage_private_voip_runtime_from_dir(&src_dir, &dst_dir, Some("26.11.12")).unwrap();
        assert_eq!(staged_exe, dst_dir.join("ZaloCall.exe"));
        assert!(is_voip_runtime_complete(&dst_dir));

        for (idx, rel) in VOIP_RUNTIME_FILES.iter().enumerate() {
            let staged_file = join_rel_path(&dst_dir, rel);
            assert!(staged_file.is_file(), "missing staged file {rel}");
            assert_eq!(
                std::fs::read(&staged_file).unwrap(),
                format!("file-{idx}-{rel}").as_bytes()
            );
        }

        let manifest = read_voip_runtime_manifest(&dst_dir).expect("manifest");
        assert_eq!(manifest.source_version.as_deref(), Some("26.11.12"));
        assert_eq!(manifest.staged_files, VOIP_RUNTIME_FILES.len());
        assert!(!voip_runtime_needs_refresh(
            &dst_dir,
            &src_dir.join("ZaloCall.exe"),
            Some("26.11.12")
        ));
        assert!(voip_runtime_needs_refresh(
            &dst_dir,
            &src_dir.join("ZaloCall.exe"),
            Some("26.12.0")
        ));

        // Second pass with identical source skips unnecessary overwrite and keeps manifest valid.
        let staged_exe_again =
            stage_private_voip_runtime_from_dir(&src_dir, &dst_dir, Some("26.11.12")).unwrap();
        assert_eq!(staged_exe_again, dst_dir.join("ZaloCall.exe"));

        // Changing ZaloCall.exe size triggers refresh detection.
        std::fs::write(src_dir.join("ZaloCall.exe"), b"updated-larger-zalocall-binary").unwrap();
        assert!(voip_runtime_needs_refresh(
            &dst_dir,
            &src_dir.join("ZaloCall.exe"),
            Some("26.11.12")
        ));

        // Missing manifest triggers refresh detection.
        std::fs::remove_file(dst_dir.join(VOIP_RUNTIME_MANIFEST_FILE)).unwrap();
        assert!(voip_runtime_needs_refresh(
            &dst_dir,
            &src_dir.join("ZaloCall.exe"),
            Some("26.11.12")
        ));

        let _ = std::fs::remove_dir_all(&src_dir);
        let _ = std::fs::remove_dir_all(&dst_dir);
    }

    #[test]
    fn extract_zalo_version_from_path_parses_versioned_ancestor() {
        let versioned = PathBuf::from("Programs")
            .join("Zalo")
            .join("Zalo-26.11.12")
            .join("plugins")
            .join("capture")
            .join("ZaloCall.exe");
        assert_eq!(
            extract_zalo_version_from_path(&versioned).as_deref(),
            Some("26.11.12")
        );

        let direct = PathBuf::from("Zalo")
            .join("plugins")
            .join("capture")
            .join("ZaloCall.exe");
        assert!(extract_zalo_version_from_path(&direct).is_none());
    }

    #[test]
    fn add_user_response_helpers_emit_add_user_with_entries() {
        let (bridge, out_rx, _weak) = new_test_bridge_with_rx(true);
        bridge
            .inner
            .on_native_ready(serde_json::json!({"type": "update", "command": "init"}));
        let _ = out_rx.try_recv();

        bridge.send_add_user_response(true, "g-10", vec!["u-1".into(), "  ".into()]);
        bridge.send_add_user_entries_response(
            Some("g-20"),
            vec![serde_json::json!({"userId": "u-2", "avatar": "https://ava/2.png"})],
        );
        bridge.send_add_user_entries_response(
            None,
            vec![serde_json::json!({"userId": "u-3", "avatar": ""})],
        );

        let mut frames = Vec::new();
        while let Ok(WriterCmd::Frame(v)) = out_rx.try_recv() {
            frames.push(v);
        }
        assert_eq!(frames.len(), 3);

        assert_eq!(frames[0]["type"], "response");
        assert_eq!(frames[0]["command"], "addUser");
        assert_eq!(frames[0]["data"]["groupId"], "g-10");
        assert_eq!(
            frames[0]["data"]["calleeIds"],
            serde_json::json!([{"userId": "u-1", "avatar": ""}])
        );

        assert_eq!(frames[1]["command"], "addUser");
        assert_eq!(frames[1]["data"]["groupId"], "g-20");
        assert_eq!(
            frames[1]["data"]["calleeIds"],
            serde_json::json!([{"userId": "u-2", "avatar": "https://ava/2.png"}])
        );

        assert_eq!(frames[2]["command"], "addUser");
        assert_eq!(frames[2]["data"]["groupId"], "");
        assert_eq!(
            frames[2]["data"]["calleeIds"],
            serde_json::json!([{"userId": "u-3", "avatar": ""}])
        );
    }
}
