//! Application data directory and storage path resolution.

use std::path::{Path, PathBuf};

use crate::error::{Result, StoreError};

const APP_FOLDER_NAME: &str = "ZaloRust";

/// Resolves the Windows `%LOCALAPPDATA%` directory via `SHGetKnownFolderPath` (cached per process).
#[cfg(windows)]
fn resolve_windows_known_local_app_data() -> Option<PathBuf> {
    use std::ffi::OsString;
    use std::os::windows::ffi::OsStringExt;
    use std::sync::OnceLock;
    use windows::Win32::System::Com::CoTaskMemFree;
    use windows::Win32::UI::Shell::{FOLDERID_LocalAppData, KF_FLAG_CREATE, SHGetKnownFolderPath};
    use windows::core::PWSTR;

    static KNOWN_LOCAL_APP_DATA: OnceLock<Option<PathBuf>> = OnceLock::new();

    KNOWN_LOCAL_APP_DATA
        .get_or_init(|| {
            struct CoTaskMemStr(PWSTR);

            impl Drop for CoTaskMemStr {
                fn drop(&mut self) {
                    if !self.0.is_null() {
                        unsafe {
                            CoTaskMemFree(Some(self.0.as_ptr().cast()));
                        }
                    }
                }
            }

            let raw =
                unsafe { SHGetKnownFolderPath(&FOLDERID_LocalAppData, KF_FLAG_CREATE, None) }
                    .ok()?;
            let guard = CoTaskMemStr(raw);
            if guard.0.is_null() {
                return None;
            }
            let wide = unsafe { guard.0.as_wide() };
            if wide.is_empty() {
                return None;
            }
            Some(PathBuf::from(OsString::from_wide(wide)))
        })
        .clone()
}

fn resolve_local_app_data_root() -> Result<PathBuf> {
    #[cfg(windows)]
    if let Some(dir) = resolve_windows_known_local_app_data() {
        return Ok(dir);
    }

    if let Some(local_app_data) = std::env::var_os("LOCALAPPDATA").filter(|v| !v.is_empty()) {
        return Ok(PathBuf::from(local_app_data));
    }

    #[cfg(not(windows))]
    {
        if let Some(xdg) = std::env::var_os("XDG_DATA_HOME").filter(|v| !v.is_empty()) {
            return Ok(PathBuf::from(xdg));
        }
        if let Some(home) = std::env::var_os("HOME").filter(|v| !v.is_empty()) {
            return Ok(PathBuf::from(home).join(".local").join("share"));
        }
    }

    let fallback = std::env::temp_dir();
    if fallback.as_os_str().is_empty() {
        return Err(StoreError::PathResolution(
            "No usable local application data or temporary directory found".to_string(),
        ));
    }
    Ok(fallback)
}

/// Ensures the parent directory of `path` exists before creating or writing a file.
pub(crate) fn ensure_parent_dir(path: &Path) -> Result<()> {
    if let Some(parent) = path.parent()
        && !parent.as_os_str().is_empty()
    {
        std::fs::create_dir_all(parent)?;
    }
    Ok(())
}

/// Returns `%LOCALAPPDATA%\ZaloRust\`, creating the directory if needed.
pub fn app_data_dir() -> Result<PathBuf> {
    let dir = resolve_local_app_data_root()?.join(APP_FOLDER_NAME);
    std::fs::create_dir_all(&dir)?;
    Ok(dir)
}

/// Returns the SQLite database file path (`%LOCALAPPDATA%\ZaloRust\zalo.db`).
pub fn db_path() -> Result<PathBuf> {
    let path = app_data_dir()?.join("zalo.db");
    ensure_parent_dir(&path)?;
    Ok(path)
}

/// Returns the DPAPI-encrypted session file path (`%LOCALAPPDATA%\ZaloRust\session.dat`).
pub fn session_path() -> Result<PathBuf> {
    let path = app_data_dir()?.join("session.dat");
    ensure_parent_dir(&path)?;
    Ok(path)
}

/// Returns the media cache directory (`%LOCALAPPDATA%\ZaloRust\cache\`), creating it if needed.
pub fn media_cache_dir() -> Result<PathBuf> {
    let dir = app_data_dir()?.join("cache");
    std::fs::create_dir_all(&dir)?;
    Ok(dir)
}

/// Returns the media cache directory (`%LOCALAPPDATA%\ZaloRust\cache\`) without creating directories.
pub fn peek_media_cache_dir() -> Option<PathBuf> {
    resolve_local_app_data_root()
        .ok()
        .map(|r| r.join(APP_FOLDER_NAME).join("cache"))
}

/// Returns the local AI models directory (`%LOCALAPPDATA%\ZaloRust\models\`), creating it if needed.
pub fn models_dir() -> Result<PathBuf> {
    let dir = app_data_dir()?.join("models");
    std::fs::create_dir_all(&dir)?;
    Ok(dir)
}

/// Returns the local AI models directory (`%LOCALAPPDATA%\ZaloRust\models\`) without creating directories.
pub fn peek_models_dir() -> Option<PathBuf> {
    resolve_local_app_data_root()
        .ok()
        .map(|r| r.join(APP_FOLDER_NAME).join("models"))
}

/// Returns the private VoIP runtime directory (`%LOCALAPPDATA%\ZaloRust\voip\`), creating it if needed.
pub fn voip_dir() -> Result<PathBuf> {
    let dir = app_data_dir()?.join("voip");
    std::fs::create_dir_all(&dir)?;
    Ok(dir)
}

/// Returns the private VoIP runtime directory (`%LOCALAPPDATA%\ZaloRust\voip\`) without creating directories.
pub fn peek_voip_dir() -> Option<PathBuf> {
    resolve_local_app_data_root()
        .ok()
        .map(|r| r.join(APP_FOLDER_NAME).join("voip"))
}

/// Returns the application logs directory (`%LOCALAPPDATA%\ZaloRust\logs\`), creating it if needed.
pub fn logs_dir() -> Result<PathBuf> {
    let dir = app_data_dir()?.join("logs");
    std::fs::create_dir_all(&dir)?;
    Ok(dir)
}

/// Sanitizes an account UID into a safe single path segment for `%LOCALAPPDATA%\ZaloRust\accounts\<uid>`.
fn sanitize_account_uid(uid: &str) -> Result<String> {
    let trimmed = uid.trim();
    if trimmed.is_empty() || trimmed.chars().all(|ch| matches!(ch, '.' | '/' | '\\')) {
        return Err(StoreError::InvalidInput(
            "Account UID must be a non-empty valid identifier".to_string(),
        ));
    }

    let mut sanitized: String = trimmed
        .chars()
        .map(|ch| {
            if ch.is_ascii_alphanumeric() || ch == '-' || ch == '_' {
                ch
            } else {
                '_'
            }
        })
        .collect();

    let upper = sanitized.to_ascii_uppercase();
    let is_reserved_device = matches!(
        upper.as_str(),
        "CON"
            | "PRN"
            | "AUX"
            | "NUL"
            | "COM1"
            | "COM2"
            | "COM3"
            | "COM4"
            | "COM5"
            | "COM6"
            | "COM7"
            | "COM8"
            | "COM9"
            | "LPT1"
            | "LPT2"
            | "LPT3"
            | "LPT4"
            | "LPT5"
            | "LPT6"
            | "LPT7"
            | "LPT8"
            | "LPT9"
    );
    if is_reserved_device {
        sanitized = format!("acct_{sanitized}");
    }

    Ok(sanitized)
}

/// Returns `%LOCALAPPDATA%\ZaloRust\accounts\`, creating it if needed.
pub fn accounts_dir() -> Result<PathBuf> {
    let dir = app_data_dir()?.join("accounts");
    std::fs::create_dir_all(&dir)?;
    Ok(dir)
}

/// Returns the DPAPI-encrypted multi-account index path (`%LOCALAPPDATA%\ZaloRust\accounts.dat`).
pub fn accounts_index_path() -> Result<PathBuf> {
    let path = app_data_dir()?.join("accounts.dat");
    ensure_parent_dir(&path)?;
    Ok(path)
}

/// Returns `%LOCALAPPDATA%\ZaloRust\accounts\<sanitized_uid>\`, creating it if needed.
pub fn account_dir(uid: &str) -> Result<PathBuf> {
    let segment = sanitize_account_uid(uid)?;
    let dir = accounts_dir()?.join(segment);
    std::fs::create_dir_all(&dir)?;
    Ok(dir)
}

/// Returns the per-account encrypted session path (`%LOCALAPPDATA%\ZaloRust\accounts\<uid>\session.dat`).
pub fn account_session_path(uid: &str) -> Result<PathBuf> {
    let path = account_dir(uid)?.join("session.dat");
    ensure_parent_dir(&path)?;
    Ok(path)
}

/// Returns the per-account SQLite database path (`%LOCALAPPDATA%\ZaloRust\accounts\<uid>\zalo.db`).
pub fn account_db_path(uid: &str) -> Result<PathBuf> {
    let path = account_dir(uid)?.join("zalo.db");
    ensure_parent_dir(&path)?;
    Ok(path)
}

/// Returns the per-account media cache directory (`%LOCALAPPDATA%\ZaloRust\accounts\<uid>\cache\`), creating it if needed.
pub fn account_media_cache_dir(uid: &str) -> Result<PathBuf> {
    let dir = account_dir(uid)?.join("cache");
    std::fs::create_dir_all(&dir)?;
    Ok(dir)
}

/// Returns the per-account media cache directory (`%LOCALAPPDATA%\ZaloRust\accounts\<uid>\cache\`) without creating directories.
pub fn peek_account_media_cache_dir(uid: &str) -> Option<PathBuf> {
    let segment = sanitize_account_uid(uid).ok()?;
    resolve_local_app_data_root()
        .ok()
        .map(|r| r.join(APP_FOLDER_NAME).join("accounts").join(segment).join("cache"))
}

/// Returns the per-account custom stickers directory (`%LOCALAPPDATA%\ZaloRust\accounts\<uid>\custom_stickers\`), creating it if needed.
pub fn account_custom_stickers_dir(uid: &str) -> Result<PathBuf> {
    let dir = account_dir(uid)?.join("custom_stickers");
    std::fs::create_dir_all(&dir)?;
    Ok(dir)
}

/// Returns the DPAPI-encrypted app lock configuration path (`%LOCALAPPDATA%\ZaloRust\app_lock.dat`).
pub fn app_lock_path() -> Result<PathBuf> {
    let path = app_data_dir()?.join("app_lock.dat");
    ensure_parent_dir(&path)?;
    Ok(path)
}

/// Returns `%LOCALAPPDATA%\ZaloRust\custom_stickers\`, creating it if needed.
pub fn custom_stickers_dir() -> Result<PathBuf> {
    let dir = app_data_dir()?.join("custom_stickers");
    std::fs::create_dir_all(&dir)?;
    Ok(dir)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn resolves_and_creates_standard_paths() {
        let root = app_data_dir().expect("app_data_dir");
        assert!(root.is_dir());
        assert_eq!(root.file_name().and_then(|s| s.to_str()), Some("ZaloRust"));

        let db = db_path().expect("db_path");
        assert_eq!(db.parent(), Some(root.as_path()));
        assert_eq!(db.file_name().and_then(|s| s.to_str()), Some("zalo.db"));

        let session = session_path().expect("session_path");
        assert_eq!(session.parent(), Some(root.as_path()));
        assert_eq!(
            session.file_name().and_then(|s| s.to_str()),
            Some("session.dat")
        );

        let cache = media_cache_dir().expect("media_cache_dir");
        assert!(cache.is_dir());
        assert_eq!(cache.parent(), Some(root.as_path()));
        assert_eq!(cache.file_name().and_then(|s| s.to_str()), Some("cache"));

        let logs = logs_dir().expect("logs_dir");
        assert!(logs.is_dir());
        assert_eq!(logs.parent(), Some(root.as_path()));
        assert_eq!(logs.file_name().and_then(|s| s.to_str()), Some("logs"));
    }

    #[test]
    fn resolves_multi_account_app_lock_and_custom_sticker_paths_safely() {
        let root = app_data_dir().expect("app_data_dir");
        let accounts = accounts_dir().expect("accounts_dir");
        assert!(accounts.is_dir());
        assert_eq!(accounts.parent(), Some(root.as_path()));
        assert_eq!(
            accounts.file_name().and_then(|s| s.to_str()),
            Some("accounts")
        );

        let index = accounts_index_path().expect("accounts_index_path");
        assert_eq!(index.parent(), Some(root.as_path()));
        assert_eq!(
            index.file_name().and_then(|s| s.to_str()),
            Some("accounts.dat")
        );

        let lock_path = app_lock_path().expect("app_lock_path");
        assert_eq!(lock_path.parent(), Some(root.as_path()));
        assert_eq!(
            lock_path.file_name().and_then(|s| s.to_str()),
            Some("app_lock.dat")
        );

        let stickers = custom_stickers_dir().expect("custom_stickers_dir");
        assert!(stickers.is_dir());
        assert_eq!(stickers.parent(), Some(root.as_path()));
        assert_eq!(
            stickers.file_name().and_then(|s| s.to_str()),
            Some("custom_stickers")
        );

        let test_uid = format!("test_acct_{}", std::process::id());
        let acct_dir = account_dir(&test_uid).expect("account_dir");
        assert!(acct_dir.is_dir());
        assert_eq!(acct_dir.parent(), Some(accounts.as_path()));
        assert_eq!(
            acct_dir.file_name().and_then(|s| s.to_str()),
            Some(test_uid.as_str())
        );

        let acct_sess = account_session_path(&test_uid).expect("account_session_path");
        assert_eq!(acct_sess.parent(), Some(acct_dir.as_path()));
        assert_eq!(
            acct_sess.file_name().and_then(|s| s.to_str()),
            Some("session.dat")
        );

        let acct_db = account_db_path(&test_uid).expect("account_db_path");
        assert_eq!(acct_db.parent(), Some(acct_dir.as_path()));
        assert_eq!(acct_db.file_name().and_then(|s| s.to_str()), Some("zalo.db"));

        let acct_cache = account_media_cache_dir(&test_uid).expect("account_media_cache_dir");
        assert!(acct_cache.is_dir());
        assert_eq!(acct_cache.parent(), Some(acct_dir.as_path()));
        assert_eq!(acct_cache.file_name().and_then(|s| s.to_str()), Some("cache"));

        let acct_stickers =
            account_custom_stickers_dir(&test_uid).expect("account_custom_stickers_dir");
        assert!(acct_stickers.is_dir());
        assert_eq!(acct_stickers.parent(), Some(acct_dir.as_path()));
        assert_eq!(
            acct_stickers.file_name().and_then(|s| s.to_str()),
            Some("custom_stickers")
        );

        let dirty_uid = format!("test_{}/..\\:*?\"<>|", std::process::id());
        let dirty_dir = account_dir(&dirty_uid).expect("sanitized dirty uid");
        assert_eq!(dirty_dir.parent(), Some(accounts.as_path()));
        let dirty_name = dirty_dir
            .file_name()
            .and_then(|s| s.to_str())
            .expect("utf8 dir name");
        assert!(
            dirty_name
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
        );

        assert!(account_dir("").is_err());
        assert!(account_dir("   ").is_err());
        assert!(account_dir("..").is_err());
        assert!(account_dir("../..").is_err());
        assert_eq!(sanitize_account_uid("CON").expect("reserved"), "acct_CON");

        let _ = std::fs::remove_dir_all(&acct_dir);
        let _ = std::fs::remove_dir_all(&dirty_dir);
    }

    #[test]
    fn peek_media_cache_helpers_match_paths_without_creating_account_dirs() {
        let root = app_data_dir().expect("app_data_dir");
        let peeked_root_cache = peek_media_cache_dir().expect("peek_media_cache_dir");
        assert_eq!(peeked_root_cache, media_cache_dir().expect("media_cache_dir"));

        let peeked_models = peek_models_dir().expect("peek_models_dir");
        let models = models_dir().expect("models_dir");
        assert!(models.is_dir());
        assert_eq!(models.parent(), Some(root.as_path()));
        assert_eq!(models.file_name().and_then(|s| s.to_str()), Some("models"));
        assert_eq!(peeked_models, models);

        let match_uid = format!("peek_match_{}", std::process::id());
        let match_acct_dir = root.join("accounts").join(&match_uid);
        let _ = std::fs::remove_dir_all(&match_acct_dir);
        let peeked_acct_cache =
            peek_account_media_cache_dir(&match_uid).expect("peek_account_media_cache_dir");
        assert!(!match_acct_dir.exists());
        assert_eq!(
            peeked_acct_cache,
            account_media_cache_dir(&match_uid).expect("account_media_cache_dir")
        );
        let _ = std::fs::remove_dir_all(&match_acct_dir);

        let bogus_uid = format!("peek_bogus_{}", std::process::id());
        let bogus_acct_dir = root.join("accounts").join(&bogus_uid);
        let _ = std::fs::remove_dir_all(&bogus_acct_dir);
        let bogus_peek = peek_account_media_cache_dir(&bogus_uid).expect("peek bogus uid");
        assert_eq!(bogus_peek, bogus_acct_dir.join("cache"));
        assert!(!bogus_acct_dir.exists());
        assert!(!bogus_peek.exists());

        assert!(peek_account_media_cache_dir("").is_none());
        assert!(peek_account_media_cache_dir("../..").is_none());
    }

    #[test]
    fn peek_voip_dir_targets_zalorust_voip_components() {
        let peeked = peek_voip_dir().expect("peek_voip_dir");
        assert_eq!(peeked.file_name().and_then(|s| s.to_str()), Some("voip"));
        assert_eq!(
            peeked
                .parent()
                .and_then(|p| p.file_name())
                .and_then(|s| s.to_str()),
            Some("ZaloRust")
        );
        assert!(peeked.ends_with(Path::new("ZaloRust").join("voip")));
    }
}
