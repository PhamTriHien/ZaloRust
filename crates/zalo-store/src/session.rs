//! Encrypted session persistence, multi-account index, and app lock vault backed by Windows DPAPI.

use std::io::ErrorKind;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use rand::RngCore;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::error::{Result, StoreError};
use crate::paths::{
    accounts_index_path, app_data_dir, app_lock_path, ensure_parent_dir, session_path,
};

const SESSION_ENTROPY: &[u8] = b"ZaloRustSessionV1";
const ACCOUNTS_ENTROPY: &[u8] = b"ZaloRustAccountsV1";
const APP_LOCK_ENTROPY: &[u8] = b"ZaloRustAppLockV1";
const PCLOUD_KEY_ENTROPY: &[u8] = b"ZaloRustPCloudKeyV1";
const APP_LOCK_PBKDF2_ITERATIONS: u32 = 100_000;
const APP_LOCK_SALT_LEN: usize = 16;
const APP_LOCK_HASH_LEN: usize = 32;
static TEMP_COUNTER: AtomicU64 = AtomicU64::new(1);

/// Self-contained HTTP cookie record persisted inside the encrypted session vault.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
pub struct StoredCookieRecord {
    pub name: String,
    pub value: String,
    pub domain: String,
    pub path: String,
    #[serde(default)]
    pub expires_epoch: Option<i64>,
    #[serde(default)]
    pub secure: bool,
    #[serde(default)]
    pub http_only: bool,
    #[serde(default)]
    pub host_only: bool,
}

/// Authenticated Zalo session credentials stored on disk via DPAPI.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
pub struct SessionCredentials {
    #[serde(default)]
    pub cookies: Vec<StoredCookieRecord>,
    pub imei: String,
    pub user_agent: String,
    #[serde(default)]
    pub language: String,
    pub uid: String,
    #[serde(default)]
    pub display_name: String,
    #[serde(default)]
    pub avatar: String,
    #[serde(default)]
    pub api_type: u32,
    #[serde(default)]
    pub api_version: u32,
    #[serde(default)]
    pub computer_name: String,
}

/// Encrypted session storage vault using Windows DPAPI (`CryptProtectData`).
#[derive(Debug, Clone)]
pub struct SessionVault {
    path: PathBuf,
}

impl SessionVault {
    /// Creates a session vault targeting `path`.
    pub fn new(path: impl Into<PathBuf>) -> Self {
        Self { path: path.into() }
    }

    /// Creates a session vault targeting the default `%LOCALAPPDATA%\ZaloRust\session.dat`.
    pub fn default_vault() -> Result<Self> {
        Ok(Self::new(session_path()?))
    }

    /// Returns the vault file path on disk.
    pub fn path(&self) -> &Path {
        &self.path
    }

    /// Encrypts and atomically saves `creds` to disk; never writes plaintext credentials.
    pub fn save(&self, creds: &SessionCredentials) -> Result<()> {
        save_dpapi_json(&self.path, SESSION_ENTROPY, creds)
    }

    /// Loads and decrypts stored credentials, returning `Ok(None)` if missing, empty, or corrupted.
    pub fn load(&self) -> Result<Option<SessionCredentials>> {
        load_dpapi_json(&self.path, SESSION_ENTROPY, "session vault")
    }

    /// Deletes the stored session file if present.
    pub fn clear(&self) -> Result<()> {
        clear_vault_file(&self.path)
    }
}

/// Summary metadata for a persisted Zalo account profile in the multi-account index.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
pub struct AccountProfileSummary {
    pub uid: String,
    #[serde(default)]
    pub display_name: String,
    #[serde(default)]
    pub avatar: String,
    #[serde(default)]
    pub api_type: u32,
    #[serde(default)]
    pub last_active_ms: i64,
    #[serde(default)]
    pub is_legacy_root: bool,
}

/// Multi-account registry persisted inside the DPAPI-encrypted `accounts.dat` index.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
pub struct AccountIndex {
    #[serde(default)]
    pub active_uid: Option<String>,
    #[serde(default)]
    pub accounts: Vec<AccountProfileSummary>,
}

impl AccountIndex {
    /// Returns the active account summary matching `active_uid` first, or the first account if unset/unmatched.
    pub fn active_account(&self) -> Option<&AccountProfileSummary> {
        if let Some(active_uid) = self
            .active_uid
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            && let Some(found) = self.accounts.iter().find(|a| a.uid == active_uid)
        {
            return Some(found);
        }
        self.accounts.first()
    }
}

/// Resolved storage paths for the currently active account (or legacy root storage).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ActiveAccountPaths {
    pub uid: Option<String>,
    pub is_legacy_root: bool,
    pub db_path: PathBuf,
    pub session_path: PathBuf,
    pub media_cache_dir: PathBuf,
    pub custom_stickers_dir: PathBuf,
}

/// Encrypted multi-account index store backed by Windows DPAPI (`accounts.dat`).
#[derive(Debug, Clone)]
pub struct AccountStore {
    path: PathBuf,
}

impl AccountStore {
    /// Creates an account index store targeting `path`.
    pub fn new(path: impl Into<PathBuf>) -> Self {
        Self { path: path.into() }
    }

    /// Creates an account index store targeting `%LOCALAPPDATA%\ZaloRust\accounts.dat`.
    pub fn default_store() -> Result<Self> {
        Ok(Self::new(accounts_index_path()?))
    }

    /// Returns the account index file path on disk.
    pub fn path(&self) -> &Path {
        &self.path
    }

    /// Loads and decrypts the account index, returning an empty index when missing or corrupted.
    pub fn load(&self) -> Result<AccountIndex> {
        Ok(load_dpapi_json(&self.path, ACCOUNTS_ENTROPY, "account index")?.unwrap_or_default())
    }

    /// Encrypts and atomically persists `index` to disk.
    pub fn save(&self, index: &AccountIndex) -> Result<()> {
        save_dpapi_json(&self.path, ACCOUNTS_ENTROPY, index)
    }

    /// Inserts or updates `summary` in the index, sorts by recent activity, and persists it.
    pub fn upsert_account(&self, mut summary: AccountProfileSummary) -> Result<AccountIndex> {
        let uid = summary.uid.trim().to_string();
        if uid.is_empty() {
            return Err(StoreError::InvalidInput(
                "Account UID must not be empty".to_string(),
            ));
        }
        summary.uid = uid;

        let mut index = self.load()?;
        if let Some(existing) = index.accounts.iter_mut().find(|a| a.uid == summary.uid) {
            *existing = summary;
        } else {
            index.accounts.push(summary);
        }
        index.accounts.sort_by(|a, b| {
            b.last_active_ms
                .cmp(&a.last_active_ms)
                .then_with(|| a.uid.cmp(&b.uid))
        });

        self.save(&index)?;
        Ok(index)
    }

    /// Removes `uid` from the account index and rotates `active_uid` if it pointed to `uid`.
    pub fn remove_account(&self, uid: &str) -> Result<AccountIndex> {
        let target = uid.trim();
        let mut index = self.load()?;
        index.accounts.retain(|a| a.uid != target);
        if index.active_uid.as_deref() == Some(target) {
            index.active_uid = index.accounts.first().map(|a| a.uid.clone());
        }
        self.save(&index)?;
        Ok(index)
    }

    /// Sets `active_uid` (or clears it when `uid` is empty/whitespace) and persists the index.
    pub fn set_active_uid(&self, uid: &str) -> Result<AccountIndex> {
        let trimmed = uid.trim();
        let mut index = self.load()?;
        index.active_uid = if trimmed.is_empty() {
            None
        } else {
            Some(trimmed.to_string())
        };
        self.save(&index)?;
        Ok(index)
    }

    /// Resolves storage paths for the active account, falling back to legacy root paths when
    /// the active account is marked `is_legacy_root` or when the index is empty while legacy root files exist.
    pub fn resolve_active_storage_paths(&self) -> Result<ActiveAccountPaths> {
        let index = self.load()?;
        if let Some(active) = index.active_account() {
            if active.is_legacy_root {
                return Ok(ActiveAccountPaths {
                    uid: Some(active.uid.clone()),
                    is_legacy_root: true,
                    db_path: crate::paths::db_path()?,
                    session_path: crate::paths::session_path()?,
                    media_cache_dir: crate::paths::media_cache_dir()?,
                    custom_stickers_dir: crate::paths::custom_stickers_dir()?,
                });
            }
            let uid = active.uid.as_str();
            return Ok(ActiveAccountPaths {
                uid: Some(active.uid.clone()),
                is_legacy_root: false,
                db_path: crate::paths::account_db_path(uid)?,
                session_path: crate::paths::account_session_path(uid)?,
                media_cache_dir: crate::paths::account_media_cache_dir(uid)?,
                custom_stickers_dir: crate::paths::account_custom_stickers_dir(uid)?,
            });
        }

        let root_db = crate::paths::db_path()?;
        let root_session = crate::paths::session_path()?;
        let is_legacy_root = root_db.exists() || root_session.exists();
        Ok(ActiveAccountPaths {
            uid: None,
            is_legacy_root,
            db_path: root_db,
            session_path: root_session,
            media_cache_dir: crate::paths::media_cache_dir()?,
            custom_stickers_dir: crate::paths::custom_stickers_dir()?,
        })
    }

    /// Shorthand returning the active account's SQLite database path.
    pub fn resolve_active_db_path(&self) -> Result<PathBuf> {
        Ok(self.resolve_active_storage_paths()?.db_path)
    }
}

/// App lock configuration persisted inside the DPAPI-encrypted `app_lock.dat` vault.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
pub struct AppLockConfig {
    #[serde(default)]
    pub enabled: bool,
    #[serde(default)]
    pub timeout_mins: u32,
    #[serde(default)]
    pub salt_hex: String,
    #[serde(default)]
    pub hash_hex: String,
}

/// Encrypted app lock configuration vault backed by Windows DPAPI (`app_lock.dat`).
#[derive(Debug, Clone)]
pub struct AppLockVault {
    path: PathBuf,
}

impl AppLockVault {
    /// Creates an app lock vault targeting `path`.
    pub fn new(path: impl Into<PathBuf>) -> Self {
        Self { path: path.into() }
    }

    /// Creates an app lock vault alongside `session_path` (`app_lock.dat` in its parent directory).
    pub fn for_session_path(session_path: &Path) -> Self {
        Self::new(sibling_vault_path(session_path, "app_lock.dat"))
    }

    /// Creates an app lock vault targeting `%LOCALAPPDATA%\ZaloRust\app_lock.dat`.
    pub fn default_vault() -> Result<Self> {
        Ok(Self::new(app_lock_path()?))
    }

    /// Returns the app lock vault file path on disk.
    pub fn path(&self) -> &Path {
        &self.path
    }

    /// Encrypts and atomically saves `cfg` to disk.
    pub fn save(&self, cfg: &AppLockConfig) -> Result<()> {
        save_dpapi_json(&self.path, APP_LOCK_ENTROPY, cfg)
    }

    /// Loads and decrypts app lock settings, returning `Ok(None)` when absent or corrupted.
    pub fn load(&self) -> Result<Option<AppLockConfig>> {
        load_dpapi_json(&self.path, APP_LOCK_ENTROPY, "app lock vault")
    }

    /// Loads and decrypts app lock settings strictly, returning `Ok(None)` only when absent
    /// and failing closed on any read, DPAPI decryption, empty-file, or JSON parsing error.
    pub fn load_strict(&self) -> Result<Option<AppLockConfig>> {
        load_dpapi_json_strict(&self.path, APP_LOCK_ENTROPY, "app lock vault")
    }

    /// Deletes the app lock configuration file if present.
    pub fn clear(&self) -> Result<()> {
        clear_vault_file(&self.path)
    }
}

/// Personal-cloud keypair record persisted inside the DPAPI-encrypted `pcloud_key.dat` vault.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
pub struct PCloudKeyRecord {
    #[serde(default)]
    pub uid: String,
    pub public_key_spki_b64: String,
    pub private_key_pkcs8_b64: String,
    #[serde(default)]
    pub key_version: i32,
    #[serde(default)]
    pub created_at_ms: i64,
}

/// Encrypted personal-cloud keypair vault backed by Windows DPAPI (`pcloud_key.dat`).
#[derive(Debug, Clone)]
pub struct PCloudKeyVault {
    path: PathBuf,
}

impl PCloudKeyVault {
    /// Creates a personal-cloud key vault targeting `path`.
    pub fn new(path: impl Into<PathBuf>) -> Self {
        Self { path: path.into() }
    }

    /// Creates a personal-cloud key vault alongside `session_path` (`pcloud_key.dat` in its parent directory).
    pub fn for_session_path(session_path: &Path) -> Self {
        Self::new(sibling_vault_path(session_path, "pcloud_key.dat"))
    }

    /// Creates a personal-cloud key vault targeting `%LOCALAPPDATA%\ZaloRust\pcloud_key.dat`.
    pub fn default_vault() -> Result<Self> {
        Ok(Self::new(app_data_dir()?.join("pcloud_key.dat")))
    }

    /// Returns the vault file path on disk.
    pub fn path(&self) -> &Path {
        &self.path
    }

    /// Encrypts and atomically saves `record` to disk; never writes plaintext key material.
    pub fn save(&self, record: &PCloudKeyRecord) -> Result<()> {
        if record.uid.trim().is_empty() {
            return Err(StoreError::InvalidInput(
                "PCloud key record UID must not be empty".to_string(),
            ));
        }
        save_dpapi_json(&self.path, PCLOUD_KEY_ENTROPY, record)
    }

    /// Loads and decrypts the stored key record, returning `Ok(None)` when absent or corrupted.
    pub fn load(&self) -> Result<Option<PCloudKeyRecord>> {
        load_dpapi_json(&self.path, PCLOUD_KEY_ENTROPY, "pcloud key vault")
    }

    /// Loads and decrypts the stored key record only when its non-empty `uid` matches `expected_uid`.
    pub fn load_for_uid(&self, expected_uid: &str) -> Result<Option<PCloudKeyRecord>> {
        let expected = expected_uid.trim();
        if expected.is_empty() {
            return Ok(None);
        }
        let Some(record) = self.load()? else {
            return Ok(None);
        };
        let stored_uid = record.uid.trim();
        if stored_uid.is_empty() || stored_uid != expected {
            return Ok(None);
        }
        Ok(Some(record))
    }

    /// Deletes the stored key vault file if present.
    pub fn clear(&self) -> Result<()> {
        clear_vault_file(&self.path)
    }
}

/// Generates a random 16-byte salt and derives a 100,000-iteration PBKDF2-HMAC-SHA256 digest
/// for `passcode`, returning `(salt_hex, hash_hex)`.
pub fn hash_app_lock_passcode(passcode: &str) -> (String, String) {
    let mut salt = [0u8; APP_LOCK_SALT_LEN];
    rand::rngs::OsRng.fill_bytes(&mut salt);
    let mut derived = [0u8; APP_LOCK_HASH_LEN];
    pbkdf2_hmac_sha256(
        passcode.as_bytes(),
        &salt,
        APP_LOCK_PBKDF2_ITERATIONS,
        &mut derived,
    );
    let salt_hex = encode_hex(&salt);
    let hash_hex = encode_hex(&derived);
    derived.fill(0);
    (salt_hex, hash_hex)
}

/// Verifies `passcode` against `cfg` using 100,000-iteration PBKDF2-HMAC-SHA256 and constant-time equality.
pub fn verify_app_lock_passcode(passcode: &str, cfg: &AppLockConfig) -> bool {
    let Some(salt) = decode_hex(&cfg.salt_hex) else {
        return false;
    };
    let Some(expected_hash) = decode_hex(&cfg.hash_hex) else {
        return false;
    };
    if salt.is_empty() || expected_hash.is_empty() {
        return false;
    }

    let mut derived = vec![0u8; expected_hash.len()];
    pbkdf2_hmac_sha256(
        passcode.as_bytes(),
        &salt,
        APP_LOCK_PBKDF2_ITERATIONS,
        &mut derived,
    );
    let matched = constant_time_eq(&derived, &expected_hash);
    derived.fill(0);
    matched
}

/// Derives `out.len()` bytes using RFC 2898 PBKDF2-HMAC-SHA256.
pub(crate) fn pbkdf2_hmac_sha256(
    password: &[u8],
    salt: &[u8],
    iterations: u32,
    out: &mut [u8],
) {
    if out.is_empty() {
        return;
    }
    let iterations = iterations.max(1);

    let mut key_block = [0u8; 64];
    if password.len() > 64 {
        let hashed = Sha256::digest(password);
        key_block[..32].copy_from_slice(&hashed);
    } else {
        key_block[..password.len()].copy_from_slice(password);
    }

    let mut ipad = [0x36u8; 64];
    let mut opad = [0x5cu8; 64];
    for ((ip, op), kb) in ipad
        .iter_mut()
        .zip(opad.iter_mut())
        .zip(key_block.iter())
    {
        *ip ^= *kb;
        *op ^= *kb;
    }
    key_block.fill(0);

    let mut inner_base = Sha256::new();
    inner_base.update(ipad);
    let mut outer_base = Sha256::new();
    outer_base.update(opad);
    ipad.fill(0);
    opad.fill(0);

    let mut offset = 0usize;
    let mut block_index = 1u32;
    while offset < out.len() {
        let mut inner = inner_base.clone();
        inner.update(salt);
        inner.update(block_index.to_be_bytes());
        let inner_hash = inner.finalize();

        let mut outer = outer_base.clone();
        outer.update(inner_hash);
        let mut u: [u8; 32] = outer.finalize().into();
        let mut acc = u;

        for _ in 1..iterations {
            let mut inner_step = inner_base.clone();
            inner_step.update(u);
            let inner_step_hash = inner_step.finalize();

            let mut outer_step = outer_base.clone();
            outer_step.update(inner_step_hash);
            u = outer_step.finalize().into();

            for (dst, src) in acc.iter_mut().zip(u.iter()) {
                *dst ^= *src;
            }
        }

        let take = (out.len() - offset).min(32);
        out[offset..offset + take].copy_from_slice(&acc[..take]);
        offset += take;
        block_index = block_index.saturating_add(1);
        u.fill(0);
        acc.fill(0);
    }
}

fn constant_time_eq(a: &[u8], b: &[u8]) -> bool {
    if a.len() != b.len() {
        return false;
    }
    let mut diff = 0u8;
    for (lhs, rhs) in a.iter().zip(b.iter()) {
        diff |= lhs ^ rhs;
    }
    std::hint::black_box(diff) == 0
}

fn encode_hex(bytes: &[u8]) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut out = String::with_capacity(bytes.len() * 2);
    for &byte in bytes {
        out.push(HEX[(byte >> 4) as usize] as char);
        out.push(HEX[(byte & 0x0f) as usize] as char);
    }
    out
}

fn decode_hex(hex: &str) -> Option<Vec<u8>> {
    let trimmed = hex.trim();
    if trimmed.is_empty() || !trimmed.len().is_multiple_of(2) {
        return None;
    }
    let mut out = Vec::with_capacity(trimmed.len() / 2);
    for &[hi_b, lo_b] in trimmed.as_bytes().as_chunks::<2>().0 {
        let hi = hex_nibble(hi_b)?;
        let lo = hex_nibble(lo_b)?;
        out.push((hi << 4) | lo);
    }
    Some(out)
}

const fn hex_nibble(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}

fn sibling_vault_path(session_path: &Path, file_name: &str) -> PathBuf {
    session_path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .map_or_else(
            || session_path.with_extension(file_name),
            |parent| parent.join(file_name),
        )
}

fn save_dpapi_json<T: Serialize>(path: &Path, entropy: &[u8], value: &T) -> Result<()> {
    ensure_parent_dir(path)?;
    let mut plaintext = serde_json::to_vec(value)?;
    let encrypted_res = protect_bytes(&plaintext, entropy);
    plaintext.fill(0);
    let encrypted = encrypted_res?;
    write_atomic(path, &encrypted)
}

fn load_dpapi_json<T: serde::de::DeserializeOwned>(
    path: &Path,
    entropy: &[u8],
    vault_label: &str,
) -> Result<Option<T>> {
    let ciphertext = match std::fs::read(path) {
        Ok(bytes) => bytes,
        Err(err) if err.kind() == ErrorKind::NotFound => return Ok(None),
        Err(err) => return Err(err.into()),
    };

    if ciphertext.is_empty() {
        tracing::warn!(path = %path.display(), vault = vault_label, "DPAPI vault is empty; ignoring");
        return Ok(None);
    }

    let mut plaintext = match unprotect_bytes(&ciphertext, entropy) {
        Ok(bytes) => bytes,
        Err(err) => {
            tracing::warn!(
                path = %path.display(),
                vault = vault_label,
                error = %err,
                "Failed to decrypt DPAPI vault; treating data as absent"
            );
            return Ok(None);
        }
    };

    let parsed = serde_json::from_slice::<T>(&plaintext);
    plaintext.fill(0);

    match parsed {
        Ok(val) => Ok(Some(val)),
        Err(err) => {
            tracing::warn!(
                path = %path.display(),
                vault = vault_label,
                error = %err,
                "Corrupted DPAPI vault JSON; treating data as absent"
            );
            Ok(None)
        }
    }
}

fn load_dpapi_json_strict<T: serde::de::DeserializeOwned>(
    path: &Path,
    entropy: &[u8],
    vault_label: &str,
) -> Result<Option<T>> {
    let ciphertext = match std::fs::read(path) {
        Ok(bytes) => bytes,
        Err(err) if err.kind() == ErrorKind::NotFound => return Ok(None),
        Err(err) => return Err(err.into()),
    };

    if ciphertext.is_empty() {
        return Err(StoreError::Crypto(format!(
            "{vault_label} is empty and cannot be decrypted"
        )));
    }

    let mut plaintext = unprotect_bytes(&ciphertext, entropy)?;
    let parsed = serde_json::from_slice::<T>(&plaintext);
    plaintext.fill(0);
    Ok(Some(parsed?))
}

fn clear_vault_file(path: &Path) -> Result<()> {
    match std::fs::remove_file(path) {
        Ok(()) => Ok(()),
        Err(err) if err.kind() == ErrorKind::NotFound => Ok(()),
        Err(err) => Err(err.into()),
    }
}

pub(crate) fn write_atomic(dest: &Path, data: &[u8]) -> Result<()> {
    let parent = dest
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    let file_name = dest
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("session.dat");
    let seq = TEMP_COUNTER.fetch_add(1, Ordering::Relaxed);
    let tmp_path = parent.join(format!(".{file_name}.{}.{seq}.tmp", std::process::id()));

    if let Err(err) = std::fs::write(&tmp_path, data) {
        let _ = std::fs::remove_file(&tmp_path);
        return Err(err.into());
    }

    if let Err(err) = std::fs::rename(&tmp_path, dest) {
        let _ = std::fs::remove_file(&tmp_path);
        return Err(err.into());
    }

    Ok(())
}

#[cfg(windows)]
struct LocalAllocGuard {
    ptr: *mut u8,
    len: usize,
}

#[cfg(windows)]
impl Drop for LocalAllocGuard {
    fn drop(&mut self) {
        use windows::Win32::Foundation::{HLOCAL, LocalFree};

        if !self.ptr.is_null() {
            unsafe {
                if self.len > 0 {
                    std::ptr::write_bytes(self.ptr, 0, self.len);
                }
                let _ = LocalFree(Some(HLOCAL(self.ptr.cast())));
            }
        }
    }
}

#[cfg(windows)]
fn protect_bytes(plaintext: &[u8], entropy: &[u8]) -> Result<Vec<u8>> {
    use windows::Win32::Security::Cryptography::{
        CRYPT_INTEGER_BLOB, CRYPTPROTECT_UI_FORBIDDEN, CryptProtectData,
    };
    use windows::core::PCWSTR;

    let data_len = u32::try_from(plaintext.len())
        .map_err(|_| StoreError::Crypto("Session payload exceeds u32 size".to_string()))?;
    let entropy_len = u32::try_from(entropy.len())
        .map_err(|_| StoreError::Crypto("Entropy exceeds u32 size".to_string()))?;

    let in_blob = CRYPT_INTEGER_BLOB {
        cbData: data_len,
        pbData: if plaintext.is_empty() {
            std::ptr::null_mut()
        } else {
            plaintext.as_ptr().cast_mut()
        },
    };
    let entropy_blob = CRYPT_INTEGER_BLOB {
        cbData: entropy_len,
        pbData: if entropy.is_empty() {
            std::ptr::null_mut()
        } else {
            entropy.as_ptr().cast_mut()
        },
    };
    let mut out_blob = CRYPT_INTEGER_BLOB::default();

    unsafe {
        CryptProtectData(
            &in_blob,
            PCWSTR::null(),
            Some(&entropy_blob),
            None,
            None,
            CRYPTPROTECT_UI_FORBIDDEN,
            &mut out_blob,
        )
    }
    .map_err(|err| StoreError::Crypto(format!("CryptProtectData failed: {err}")))?;

    let out_len = out_blob.cbData as usize;
    let _guard = LocalAllocGuard {
        ptr: out_blob.pbData,
        len: 0,
    };
    if out_blob.pbData.is_null() || out_len == 0 {
        return Ok(Vec::new());
    }
    let slice = unsafe { std::slice::from_raw_parts(out_blob.pbData, out_len) };
    Ok(slice.to_vec())
}

#[cfg(windows)]
fn unprotect_bytes(ciphertext: &[u8], entropy: &[u8]) -> Result<Vec<u8>> {
    use windows::Win32::Security::Cryptography::{
        CRYPT_INTEGER_BLOB, CRYPTPROTECT_UI_FORBIDDEN, CryptUnprotectData,
    };

    let data_len = u32::try_from(ciphertext.len())
        .map_err(|_| StoreError::Crypto("Ciphertext payload exceeds u32 size".to_string()))?;
    let entropy_len = u32::try_from(entropy.len())
        .map_err(|_| StoreError::Crypto("Entropy exceeds u32 size".to_string()))?;

    let in_blob = CRYPT_INTEGER_BLOB {
        cbData: data_len,
        pbData: if ciphertext.is_empty() {
            std::ptr::null_mut()
        } else {
            ciphertext.as_ptr().cast_mut()
        },
    };
    let entropy_blob = CRYPT_INTEGER_BLOB {
        cbData: entropy_len,
        pbData: if entropy.is_empty() {
            std::ptr::null_mut()
        } else {
            entropy.as_ptr().cast_mut()
        },
    };
    let mut out_blob = CRYPT_INTEGER_BLOB::default();

    unsafe {
        CryptUnprotectData(
            &in_blob,
            None,
            Some(&entropy_blob),
            None,
            None,
            CRYPTPROTECT_UI_FORBIDDEN,
            &mut out_blob,
        )
    }
    .map_err(|err| StoreError::Crypto(format!("CryptUnprotectData failed: {err}")))?;

    let out_len = out_blob.cbData as usize;
    let _guard = LocalAllocGuard {
        ptr: out_blob.pbData,
        len: out_len,
    };
    if out_blob.pbData.is_null() || out_len == 0 {
        return Ok(Vec::new());
    }
    let slice = unsafe { std::slice::from_raw_parts(out_blob.pbData, out_len) };
    Ok(slice.to_vec())
}

#[cfg(not(windows))]
fn protect_bytes(_plaintext: &[u8], _entropy: &[u8]) -> Result<Vec<u8>> {
    Err(StoreError::Crypto(
        "DPAPI session encryption requires Windows".to_string(),
    ))
}

#[cfg(not(windows))]
fn unprotect_bytes(_ciphertext: &[u8], _entropy: &[u8]) -> Result<Vec<u8>> {
    Err(StoreError::Crypto(
        "DPAPI session decryption requires Windows".to_string(),
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(windows)]
    fn temp_vault_path(label: &str) -> PathBuf {
        let seq = TEMP_COUNTER.fetch_add(1, Ordering::Relaxed);
        std::env::temp_dir()
            .join(format!(
                "zalorust_session_test_{}_{}_{}",
                label,
                std::process::id(),
                seq
            ))
            .join("session.dat")
    }

    #[cfg(windows)]
    fn sample_credentials() -> SessionCredentials {
        SessionCredentials {
            cookies: vec![
                StoredCookieRecord {
                    name: "zpw_sek".to_string(),
                    value: "secret-cookie-token-xyz".to_string(),
                    domain: ".zalo.me".to_string(),
                    path: "/".to_string(),
                    expires_epoch: Some(1_900_000_000),
                    secure: true,
                    http_only: true,
                    host_only: false,
                },
                StoredCookieRecord {
                    name: "zpsid".to_string(),
                    value: "session-id-abc".to_string(),
                    domain: "chat.zalo.me".to_string(),
                    path: "/".to_string(),
                    expires_epoch: None,
                    secure: true,
                    http_only: false,
                    host_only: true,
                },
            ],
            imei: "imei-device-123456".to_string(),
            user_agent: "Mozilla/5.0 ZaloRustTest".to_string(),
            language: "vi".to_string(),
            uid: "8844221100".to_string(),
            display_name: "Nguyen Van A".to_string(),
            avatar: "https://s120-ava-talk.zadn.vn/example.jpg".to_string(),
            api_type: 0,
            api_version: 0,
            computer_name: String::new(),
        }
    }

    #[cfg(windows)]
    #[test]
    fn dpapi_round_trip_never_writes_plaintext_and_clear_removes_file() {
        let vault_path = temp_vault_path("roundtrip");
        let root_dir = vault_path.parent().expect("parent").to_path_buf();
        let vault = SessionVault::new(&vault_path);
        let creds = sample_credentials();

        vault.save(&creds).expect("save credentials");
        let raw_on_disk = std::fs::read(&vault_path).expect("read encrypted file");
        assert!(!raw_on_disk.is_empty());

        let raw_text = String::from_utf8_lossy(&raw_on_disk);
        assert!(!raw_text.contains("secret-cookie-token-xyz"));
        assert!(!raw_text.contains("imei-device-123456"));
        assert!(!raw_text.contains("8844221100"));
        assert!(serde_json::from_slice::<SessionCredentials>(&raw_on_disk).is_err());

        let loaded = vault.load().expect("load credentials").expect("some creds");
        assert_eq!(loaded, creds);

        vault.clear().expect("clear vault");
        assert!(!vault_path.exists());
        assert_eq!(vault.load().expect("load after clear"), None);

        let _ = std::fs::remove_dir_all(root_dir);
    }

    #[cfg(windows)]
    #[test]
    fn empty_and_corrupted_vault_files_are_handled_cleanly() {
        let vault_path = temp_vault_path("corrupted");
        let root_dir = vault_path.parent().expect("parent").to_path_buf();
        std::fs::create_dir_all(&root_dir).expect("create dir");
        let vault = SessionVault::new(&vault_path);

        assert_eq!(vault.load().expect("missing file returns None"), None);

        std::fs::write(&vault_path, b"").expect("write empty file");
        assert_eq!(vault.load().expect("empty file returns None"), None);

        std::fs::write(&vault_path, b"not-valid-dpapi-ciphertext").expect("write garbage");
        assert_eq!(vault.load().expect("corrupted file returns None"), None);
        assert!(unprotect_bytes(b"not-valid-dpapi-ciphertext", SESSION_ENTROPY).is_err());

        let invalid_json_protected =
            protect_bytes(b"{broken json", SESSION_ENTROPY).expect("protect bad json");
        std::fs::write(&vault_path, invalid_json_protected).expect("write encrypted bad json");
        assert_eq!(vault.load().expect("invalid json returns None"), None);

        let _ = std::fs::remove_dir_all(root_dir);
    }

    #[cfg(windows)]
    #[test]
    fn legacy_json_without_desktop_fields_loads_with_defaults() {
        let vault_path = temp_vault_path("legacy");
        let root_dir = vault_path.parent().expect("parent").to_path_buf();
        std::fs::create_dir_all(&root_dir).expect("create dir");
        let vault = SessionVault::new(&vault_path);

        let legacy_json = br#"{
            "cookies": [
                {
                    "name": "zpw_sek",
                    "value": "legacy-cookie-token",
                    "domain": ".zalo.me",
                    "path": "/",
                    "expires_epoch": 1900000000,
                    "secure": true,
                    "http_only": true,
                    "host_only": false
                }
            ],
            "imei": "legacy-imei-001",
            "user_agent": "Mozilla/5.0 ZaloRustLegacy",
            "language": "vi",
            "uid": "123456789",
            "display_name": "Legacy User",
            "avatar": "https://s120-ava-talk.zadn.vn/legacy.jpg"
        }"#;
        let protected = protect_bytes(legacy_json, SESSION_ENTROPY).expect("protect legacy json");
        std::fs::write(&vault_path, protected).expect("write legacy vault");

        let loaded = vault
            .load()
            .expect("load legacy credentials")
            .expect("some legacy creds");
        assert_eq!(loaded.uid, "123456789");
        assert_eq!(loaded.imei, "legacy-imei-001");
        assert_eq!(loaded.user_agent, "Mozilla/5.0 ZaloRustLegacy");
        assert_eq!(loaded.language, "vi");
        assert_eq!(loaded.display_name, "Legacy User");
        assert_eq!(loaded.avatar, "https://s120-ava-talk.zadn.vn/legacy.jpg");
        assert_eq!(loaded.cookies.len(), 1);
        assert_eq!(loaded.cookies[0].name, "zpw_sek");
        assert_eq!(loaded.cookies[0].value, "legacy-cookie-token");
        assert_eq!(loaded.api_type, 0);
        assert_eq!(loaded.api_version, 0);
        assert!(loaded.computer_name.is_empty());

        let _ = std::fs::remove_dir_all(root_dir);
    }

    #[cfg(windows)]
    #[test]
    fn desktop_session_credentials_round_trip() {
        let vault_path = temp_vault_path("desktop_roundtrip");
        let root_dir = vault_path.parent().expect("parent").to_path_buf();
        let vault = SessionVault::new(&vault_path);

        let mut creds = sample_credentials();
        creds.api_type = 24;
        creds.api_version = 697;
        creds.computer_name = "WORKSTATION".to_string();

        vault.save(&creds).expect("save desktop credentials");
        let loaded = vault
            .load()
            .expect("load desktop credentials")
            .expect("some desktop creds");
        assert_eq!(loaded, creds);
        assert_eq!(loaded.api_type, 24);
        assert_eq!(loaded.api_version, 697);
        assert_eq!(loaded.computer_name, "WORKSTATION");

        let _ = std::fs::remove_dir_all(root_dir);
    }

    #[test]
    fn pbkdf2_hmac_sha256_matches_standard_vectors() {
        let mut dk1 = [0u8; 32];
        pbkdf2_hmac_sha256(b"password", b"0123456789abcdef", 1, &mut dk1);
        assert_eq!(
            encode_hex(&dk1),
            "ef9d5f6add4a5d19f4a7fc92b48f2351ea95bb977642c0071ed4e4010a42cb6c"
        );

        let mut dk100k = [0u8; 32];
        pbkdf2_hmac_sha256(b"password", b"0123456789abcdef", 100_000, &mut dk100k);
        assert_eq!(
            encode_hex(&dk100k),
            "a75190a792cd59d6d9c8c3a63b11c276ad449972b7886e1c2d819c286053366f"
        );

        let mut dk_long = [0u8; 32];
        pbkdf2_hmac_sha256(
            b"a-very-long-password-exceeding-sixty-four-bytes-for-hmac-sha256-block-size-check-1234567890",
            b"0123456789abcdef",
            2,
            &mut dk_long,
        );
        assert_eq!(
            encode_hex(&dk_long),
            "db65ef67c40f29943294544cd95a312444ef5efdc343d56c4ad0b625caaf2457"
        );
    }

    #[cfg(windows)]
    #[test]
    fn account_store_dpapi_roundtrip_upsert_active_and_remove() {
        let dir = temp_vault_path("accounts")
            .parent()
            .expect("parent")
            .to_path_buf();
        let store_path = dir.join("accounts.dat");
        let store = AccountStore::new(&store_path);

        let initial = store.load().expect("missing accounts.dat returns empty");
        assert_eq!(initial, AccountIndex::default());

        assert!(
            store
                .upsert_account(AccountProfileSummary {
                    uid: "   ".to_string(),
                    ..Default::default()
                })
                .is_err()
        );

        let acct1 = AccountProfileSummary {
            uid: "111222333".to_string(),
            display_name: "Legacy Root User".to_string(),
            avatar: "https://cdn.example/1.jpg".to_string(),
            api_type: 24,
            last_active_ms: 1_000,
            is_legacy_root: true,
        };
        let acct2 = AccountProfileSummary {
            uid: "444555666".to_string(),
            display_name: "Work Account".to_string(),
            avatar: "https://cdn.example/2.jpg".to_string(),
            api_type: 30,
            last_active_ms: 2_000,
            is_legacy_root: false,
        };

        store.upsert_account(acct1.clone()).expect("upsert acct1");
        let after_second = store.upsert_account(acct2.clone()).expect("upsert acct2");
        assert_eq!(after_second.accounts.len(), 2);
        assert_eq!(after_second.accounts[0], acct2);
        assert_eq!(after_second.accounts[1], acct1);

        let raw_on_disk = std::fs::read(&store_path).expect("read accounts.dat");
        let raw_text = String::from_utf8_lossy(&raw_on_disk);
        assert!(!raw_text.contains("111222333"));
        assert!(!raw_text.contains("Legacy Root User"));

        let after_active = store.set_active_uid("111222333").expect("set active");
        assert_eq!(after_active.active_uid.as_deref(), Some("111222333"));

        let mut updated_acct1 = acct1.clone();
        updated_acct1.display_name = "Legacy Root Updated".to_string();
        updated_acct1.last_active_ms = 5_000;
        let after_update = store.upsert_account(updated_acct1.clone()).expect("update acct1");
        assert_eq!(after_update.accounts.len(), 2);
        assert_eq!(after_update.accounts[0], updated_acct1);

        let after_remove = store.remove_account("111222333").expect("remove acct1");
        assert_eq!(after_remove.accounts, vec![acct2]);
        assert_eq!(after_remove.active_uid.as_deref(), Some("444555666"));

        let cleared_active = store.set_active_uid("").expect("clear active uid");
        assert_eq!(cleared_active.active_uid, None);

        std::fs::write(&store_path, b"corrupted").expect("write corrupted");
        assert_eq!(
            store.load().expect("corrupted returns default"),
            AccountIndex::default()
        );

        let _ = std::fs::remove_dir_all(dir);
    }

    #[cfg(windows)]
    #[test]
    fn app_lock_vault_and_passcode_hashing_verification() {
        let dir = temp_vault_path("app_lock")
            .parent()
            .expect("parent")
            .to_path_buf();
        let lock_path = dir.join("app_lock.dat");
        let vault = AppLockVault::new(&lock_path);

        assert_eq!(vault.load().expect("missing app_lock returns None"), None);

        let (salt_a, hash_a) = hash_app_lock_passcode("258096");
        let (salt_b, hash_b) = hash_app_lock_passcode("258096");
        assert_eq!(salt_a.len(), 32);
        assert_eq!(hash_a.len(), 64);
        assert_ne!(salt_a, salt_b);
        assert_ne!(hash_a, hash_b);

        let cfg = AppLockConfig {
            enabled: true,
            timeout_mins: 15,
            salt_hex: salt_a.clone(),
            hash_hex: hash_a.clone(),
        };
        assert!(verify_app_lock_passcode("258096", &cfg));
        assert!(!verify_app_lock_passcode("258097", &cfg));
        assert!(!verify_app_lock_passcode("", &cfg));
        assert!(!verify_app_lock_passcode("258096", &AppLockConfig::default()));
        assert!(!verify_app_lock_passcode(
            "258096",
            &AppLockConfig {
                enabled: true,
                timeout_mins: 5,
                salt_hex: "not-hex!".to_string(),
                hash_hex: hash_a.clone(),
            }
        ));

        vault.save(&cfg).expect("save app lock");
        let raw = std::fs::read(&lock_path).expect("read encrypted app_lock.dat");
        let raw_text = String::from_utf8_lossy(&raw);
        assert!(!raw_text.contains(&hash_a));
        assert!(!raw_text.contains(&salt_a));

        let loaded = vault.load().expect("load app lock").expect("some config");
        assert_eq!(loaded, cfg);
        assert!(verify_app_lock_passcode("258096", &loaded));

        vault.clear().expect("clear app lock");
        assert!(!lock_path.exists());
        assert_eq!(vault.load().expect("load after clear"), None);

        let _ = std::fs::remove_dir_all(dir);
    }

    #[cfg(windows)]
    #[test]
    fn account_store_resolve_active_storage_paths_handles_legacy_and_per_account() {
        let dir = temp_vault_path("resolve_storage")
            .parent()
            .expect("parent")
            .to_path_buf();
        let store_path = dir.join("accounts.dat");
        let store = AccountStore::new(&store_path);

        let empty_resolved = store
            .resolve_active_storage_paths()
            .expect("resolve empty index");
        assert_eq!(empty_resolved.uid, None);
        assert_eq!(
            empty_resolved.db_path,
            crate::paths::db_path().expect("root db_path")
        );
        assert_eq!(
            empty_resolved.session_path,
            crate::paths::session_path().expect("root session_path")
        );
        assert_eq!(
            empty_resolved.media_cache_dir,
            crate::paths::media_cache_dir().expect("root media_cache_dir")
        );
        assert_eq!(
            empty_resolved.custom_stickers_dir,
            crate::paths::custom_stickers_dir().expect("root custom_stickers_dir")
        );

        let legacy_uid = format!("legacy_test_{}", std::process::id());
        let work_uid = format!("work_test_{}", std::process::id());
        store
            .upsert_account(AccountProfileSummary {
                uid: legacy_uid.clone(),
                display_name: "Legacy".to_string(),
                last_active_ms: 1_000,
                is_legacy_root: true,
                ..Default::default()
            })
            .expect("upsert legacy");
        store
            .upsert_account(AccountProfileSummary {
                uid: work_uid.clone(),
                display_name: "Work".to_string(),
                last_active_ms: 2_000,
                is_legacy_root: false,
                ..Default::default()
            })
            .expect("upsert work");

        let index = store.load().expect("load index");
        assert_eq!(
            index.active_account().map(|a| a.uid.as_str()),
            Some(work_uid.as_str())
        );

        let work_paths = store
            .resolve_active_storage_paths()
            .expect("resolve work paths");
        assert_eq!(work_paths.uid.as_deref(), Some(work_uid.as_str()));
        assert!(!work_paths.is_legacy_root);
        assert_eq!(
            work_paths.db_path,
            crate::paths::account_db_path(&work_uid).expect("work db")
        );
        assert_eq!(
            work_paths.session_path,
            crate::paths::account_session_path(&work_uid).expect("work session")
        );
        assert_eq!(
            work_paths.media_cache_dir,
            crate::paths::account_media_cache_dir(&work_uid).expect("work cache")
        );
        assert_eq!(
            work_paths.custom_stickers_dir,
            crate::paths::account_custom_stickers_dir(&work_uid).expect("work stickers")
        );
        assert_eq!(
            store.resolve_active_db_path().expect("resolve work db"),
            work_paths.db_path
        );

        store.set_active_uid(&legacy_uid).expect("activate legacy");
        let legacy_paths = store
            .resolve_active_storage_paths()
            .expect("resolve legacy paths");
        assert_eq!(legacy_paths.uid.as_deref(), Some(legacy_uid.as_str()));
        assert!(legacy_paths.is_legacy_root);
        assert_eq!(
            legacy_paths.db_path,
            crate::paths::db_path().expect("root db")
        );
        assert_eq!(
            legacy_paths.session_path,
            crate::paths::session_path().expect("root session")
        );
        assert_eq!(
            legacy_paths.media_cache_dir,
            crate::paths::media_cache_dir().expect("root cache")
        );
        assert_eq!(
            legacy_paths.custom_stickers_dir,
            crate::paths::custom_stickers_dir().expect("root stickers")
        );

        if let Ok(work_dir) = crate::paths::account_dir(&work_uid) {
            let _ = std::fs::remove_dir_all(work_dir);
        }
        let _ = std::fs::remove_dir_all(dir);
    }

    #[cfg(windows)]
    #[test]
    fn pcloud_key_vault_dpapi_round_trip_never_writes_plaintext() {
        let session_file = temp_vault_path("pcloud_key");
        let root_dir = session_file.parent().expect("parent").to_path_buf();
        let vault = PCloudKeyVault::for_session_path(&session_file);
        assert_eq!(vault.path(), root_dir.join("pcloud_key.dat"));
        assert_eq!(
            PCloudKeyVault::for_session_path(Path::new("")).path(),
            Path::new("").with_extension("pcloud_key.dat")
        );

        assert_eq!(vault.load().expect("missing pcloud key returns None"), None);

        let record = PCloudKeyRecord {
            uid: "8844221100".to_string(),
            public_key_spki_b64: "MIIBIjANBgkqhkiG9w0BAQEFAAOCAQ8AMIIBCgKCAQEATestPubKey"
                .to_string(),
            private_key_pkcs8_b64: "MIIEvQIBADANBgkqhkiG9w0BAQEFAASCBKcwggSjTestPrivKey"
                .to_string(),
            key_version: 3,
            created_at_ms: 1_700_000_000_000,
        };

        assert!(
            vault
                .save(&PCloudKeyRecord {
                    uid: "   ".to_string(),
                    ..record.clone()
                })
                .is_err()
        );

        vault.save(&record).expect("save pcloud key record");
        let raw_on_disk = std::fs::read(vault.path()).expect("read encrypted pcloud key file");
        assert!(!raw_on_disk.is_empty());

        let raw_text = String::from_utf8_lossy(&raw_on_disk);
        assert!(!raw_text.contains(&record.uid));
        assert!(!raw_text.contains(&record.public_key_spki_b64));
        assert!(!raw_text.contains(&record.private_key_pkcs8_b64));
        assert!(serde_json::from_slice::<PCloudKeyRecord>(&raw_on_disk).is_err());

        let loaded = vault
            .load()
            .expect("load pcloud key record")
            .expect("some pcloud key record");
        assert_eq!(loaded, record);

        std::fs::write(vault.path(), b"").expect("write empty file");
        assert_eq!(vault.load().expect("empty file returns None"), None);

        std::fs::write(vault.path(), b"not-valid-dpapi-ciphertext").expect("write garbage");
        assert_eq!(vault.load().expect("corrupted file returns None"), None);
        assert!(unprotect_bytes(b"not-valid-dpapi-ciphertext", PCLOUD_KEY_ENTROPY).is_err());

        let wrong_entropy = protect_bytes(b"{}", SESSION_ENTROPY).expect("protect wrong entropy");
        std::fs::write(vault.path(), wrong_entropy).expect("write wrong entropy ciphertext");
        assert_eq!(vault.load().expect("wrong entropy returns None"), None);

        let invalid_json =
            protect_bytes(b"{broken json", PCLOUD_KEY_ENTROPY).expect("protect invalid json");
        std::fs::write(vault.path(), invalid_json).expect("write invalid json ciphertext");
        assert_eq!(vault.load().expect("invalid json returns None"), None);

        vault.save(&record).expect("re-save pcloud key record");
        assert!(vault.path().exists());
        vault.clear().expect("clear pcloud key vault");
        assert!(!vault.path().exists());
        assert_eq!(vault.load().expect("load after clear returns None"), None);
        vault.clear().expect("idempotent clear");

        let _ = std::fs::remove_dir_all(root_dir);
    }

    #[cfg(windows)]
    #[test]
    fn pcloud_key_vault_load_for_uid_enforces_account_isolation() {
        let session_file = temp_vault_path("pcloud_key_isolation");
        let root_dir = session_file.parent().expect("parent").to_path_buf();
        let vault = PCloudKeyVault::for_session_path(&session_file);

        assert_eq!(
            vault.load_for_uid("111").expect("missing vault returns None"),
            None
        );

        let record = PCloudKeyRecord {
            uid: "111".to_string(),
            public_key_spki_b64: "pub-111".to_string(),
            private_key_pkcs8_b64: "priv-111".to_string(),
            key_version: 1,
            created_at_ms: 1_700_000_000_111,
        };

        assert!(matches!(
            vault.save(&PCloudKeyRecord {
                uid: String::new(),
                ..record.clone()
            }),
            Err(StoreError::InvalidInput(_))
        ));
        assert!(matches!(
            vault.save(&PCloudKeyRecord {
                uid: "   ".to_string(),
                ..record.clone()
            }),
            Err(StoreError::InvalidInput(_))
        ));

        vault.save(&record).expect("save record for uid 111");
        assert_eq!(
            vault.load_for_uid("111").expect("matching uid returns Some"),
            Some(record.clone())
        );
        assert_eq!(
            vault
                .load_for_uid(" 111 ")
                .expect("trimmed matching uid returns Some"),
            Some(record)
        );
        assert_eq!(
            vault
                .load_for_uid("222")
                .expect("different uid returns None"),
            None
        );
        assert_eq!(
            vault.load_for_uid("").expect("empty uid returns None"),
            None
        );
        assert_eq!(
            vault
                .load_for_uid("   ")
                .expect("whitespace uid returns None"),
            None
        );

        let legacy_json = br#"{
            "public_key_spki_b64": "legacy-pub",
            "private_key_pkcs8_b64": "legacy-priv",
            "key_version": 1,
            "created_at_ms": 1700000000000
        }"#;
        let protected_legacy =
            protect_bytes(legacy_json, PCLOUD_KEY_ENTROPY).expect("protect legacy pcloud json");
        std::fs::write(vault.path(), protected_legacy).expect("write legacy pcloud key vault");

        let legacy_raw = vault
            .load()
            .expect("raw load of legacy pcloud key")
            .expect("legacy record present");
        assert!(legacy_raw.uid.is_empty());
        assert_eq!(
            vault
                .load_for_uid("111")
                .expect("legacy record missing uid fails closed"),
            None
        );

        let _ = std::fs::remove_dir_all(root_dir);
    }

    #[cfg(windows)]
    #[test]
    fn app_lock_vault_for_session_path_isolates_accounts() {
        let base_dir = temp_vault_path("app_lock_isolation")
            .parent()
            .expect("parent")
            .to_path_buf();
        let session_a = base_dir.join("accounts").join("uid-A").join("session.dat");
        let session_b = base_dir.join("accounts").join("uid-B").join("session.dat");
        let legacy_session = base_dir.join("session.dat");

        let vault_a = AppLockVault::for_session_path(&session_a);
        let vault_b = AppLockVault::for_session_path(&session_b);
        let legacy_vault = AppLockVault::for_session_path(&legacy_session);

        assert_eq!(
            vault_a.path(),
            base_dir.join("accounts").join("uid-A").join("app_lock.dat")
        );
        assert_eq!(
            vault_b.path(),
            base_dir.join("accounts").join("uid-B").join("app_lock.dat")
        );
        assert_eq!(legacy_vault.path(), base_dir.join("app_lock.dat"));
        assert_ne!(vault_a.path(), vault_b.path());
        assert_eq!(
            AppLockVault::for_session_path(Path::new("")).path(),
            Path::new("").with_extension("app_lock.dat")
        );

        let (salt_a, hash_a) = hash_app_lock_passcode("111111");
        let cfg_a = AppLockConfig {
            enabled: true,
            timeout_mins: 5,
            salt_hex: salt_a,
            hash_hex: hash_a,
        };
        vault_a.save(&cfg_a).expect("save uid-A app lock");

        assert_eq!(
            vault_a.load_strict().expect("load uid-A app lock"),
            Some(cfg_a)
        );
        assert_eq!(
            vault_b.load_strict().expect("uid-B remains isolated/absent"),
            None
        );
        assert_eq!(
            legacy_vault
                .load_strict()
                .expect("legacy root remains isolated/absent"),
            None
        );

        let _ = std::fs::remove_dir_all(base_dir);
    }

    #[cfg(windows)]
    #[test]
    fn app_lock_vault_load_strict_fails_closed_on_corrupt_or_invalid_vault() {
        let dir = temp_vault_path("app_lock_strict")
            .parent()
            .expect("parent")
            .to_path_buf();
        let lock_path = dir.join("app_lock.dat");
        let vault = AppLockVault::new(&lock_path);

        assert_eq!(vault.load_strict().expect("missing returns None"), None);

        let (salt, hash) = hash_app_lock_passcode("258096");
        let cfg = AppLockConfig {
            enabled: true,
            timeout_mins: 10,
            salt_hex: salt,
            hash_hex: hash,
        };
        vault.save(&cfg).expect("save valid app lock");
        assert_eq!(
            vault.load_strict().expect("valid vault returns Some"),
            Some(cfg)
        );

        std::fs::write(&lock_path, b"").expect("write empty file");
        assert!(matches!(
            vault.load_strict(),
            Err(StoreError::Crypto(_))
        ));

        std::fs::write(&lock_path, b"not-valid-dpapi-ciphertext").expect("write corrupt bytes");
        assert!(matches!(
            vault.load_strict(),
            Err(StoreError::Crypto(_))
        ));

        let wrong_entropy = protect_bytes(b"{}", SESSION_ENTROPY).expect("protect wrong entropy");
        std::fs::write(&lock_path, wrong_entropy).expect("write wrong entropy");
        assert!(matches!(
            vault.load_strict(),
            Err(StoreError::Crypto(_))
        ));

        let invalid_json =
            protect_bytes(b"{broken json", APP_LOCK_ENTROPY).expect("protect invalid json");
        std::fs::write(&lock_path, invalid_json).expect("write invalid json");
        assert!(matches!(
            vault.load_strict(),
            Err(StoreError::Json(_))
        ));

        let _ = std::fs::remove_dir_all(dir);
    }
}
