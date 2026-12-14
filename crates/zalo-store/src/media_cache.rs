//! Async disk media cache with MD5 URL keying, atomic writes, and size pruning.

use std::collections::HashMap;
use std::fmt::Write as _;
use std::io::{ErrorKind, Read as _, SeekFrom};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Weak};
use std::time::{Duration, Instant, SystemTime};

use md5::{Digest, Md5};
use sha2::{Digest as _, Sha256};
use tokio::io::{AsyncSeekExt, AsyncWriteExt};
use tokio::sync::Mutex;

use crate::error::{Result, StoreError};
use crate::paths::{ensure_parent_dir, media_cache_dir};

const DEFAULT_FETCH_TIMEOUT: Duration = Duration::from_secs(120);
const STREAM_CONNECT_TIMEOUT: Duration = Duration::from_secs(20);
const STREAM_READ_TIMEOUT: Duration = Duration::from_secs(60);
const ZALO_REFERER: &str = "https://chat.zalo.me/";
const INFLIGHT_PRUNE_THRESHOLD: usize = 64;
const ORPHAN_TMP_MAX_AGE: Duration = Duration::from_secs(300);

/// Computes the lowercase 32-character MD5 hex digest for a media URL.
pub fn url_cache_key(url: &str) -> String {
    let digest = Md5::digest(url.as_bytes());
    let mut out = String::with_capacity(32);
    for byte in digest {
        let _ = write!(&mut out, "{byte:02x}");
    }
    out
}

/// Deterministic media cache category inferred from a cached file's header magic bytes.
///
/// Classification rules (applied in order on the leading 32 bytes):
/// - `ImagesVideo`: JPEG (`FF D8 FF`), PNG, GIF87a/89a, BMP, TIFF, AVI (`RIFF....AVI `),
///   Matroska/WebM (`1A 45 DF A3`), FLV (`FLV\x01`), and non-audio ISO-BMFF (`ftyp` containers).
/// - `Stickers`: WebP (`RIFF....WEBP`).
/// - `Voice`: `#!AMR`, `OggS`, `RIFF....WAVE`, `fLaC`, `ID3`, `ADIF`, ISO-BMFF audio brands
///   (`M4A `, `M4B `, `M4P `, `mp4a`), and raw ADTS AAC / MP3 frame-sync headers.
/// - `Other`: any empty or unrecognized payload (e.g. PDF, ZIP, plain documents).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CacheCategory {
    ImagesVideo,
    Stickers,
    Voice,
    Other,
}

/// Per-category byte and file counts across cached entries in [`MediaCache::base_dir`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct CacheCategoryStats {
    pub images_video_bytes: u64,
    pub images_video_files: usize,
    pub stickers_bytes: u64,
    pub stickers_files: usize,
    pub voice_bytes: u64,
    pub voice_files: usize,
    pub other_bytes: u64,
    pub other_files: usize,
}

/// Cooperative cancellation and pause flags for [`MediaCache::save_user_download_resumable`].
#[derive(Debug, Clone, Default)]
pub struct DownloadControl {
    pub cancel: Arc<AtomicBool>,
    pub pause: Arc<AtomicBool>,
}

/// Progress telemetry snapshot reported during a resumable download.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct DownloadProgressInfo {
    pub downloaded_bytes: u64,
    pub total_bytes: Option<u64>,
    pub bytes_per_sec: u64,
    pub eta_secs: Option<u64>,
    pub paused: bool,
}

/// Outcome returned by [`MediaCache::save_user_download_resumable`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DownloadOutcome {
    Completed(PathBuf),
    Paused {
        part_path: PathBuf,
        downloaded_bytes: u64,
        total_bytes: Option<u64>,
    },
}

/// Builds a `reqwest::Client` with the standard media timeout and an optional
/// HTTP, HTTPS, or SOCKS proxy URL (ignoring `None` or whitespace-only strings).
pub fn build_media_client(proxy_url: Option<&str>) -> Result<reqwest::Client> {
    zalo_proto::http::ensure_rustls_provider();
    let mut builder = reqwest::Client::builder()
        .timeout(DEFAULT_FETCH_TIMEOUT)
        .pool_idle_timeout(Duration::from_secs(15))
        .pool_max_idle_per_host(2);
    if let Some(raw) = proxy_url.map(str::trim).filter(|s| !s.is_empty()) {
        builder = builder.proxy(reqwest::Proxy::all(raw)?);
    }
    Ok(builder.build()?)
}

/// Builds a `reqwest::Client` without a total request timeout for long streaming downloads,
/// configuring `connect_timeout(20s)`, `read_timeout(60s)`, and an optional proxy URL.
pub fn build_streaming_media_client(proxy_url: Option<&str>) -> Result<reqwest::Client> {
    zalo_proto::http::ensure_rustls_provider();
    let mut builder = reqwest::Client::builder()
        .connect_timeout(STREAM_CONNECT_TIMEOUT)
        .read_timeout(STREAM_READ_TIMEOUT)
        .pool_idle_timeout(Duration::from_secs(15))
        .pool_max_idle_per_host(2);
    if let Some(raw) = proxy_url.map(str::trim).filter(|s| !s.is_empty()) {
        builder = builder.proxy(reqwest::Proxy::all(raw)?);
    }
    Ok(builder.build()?)
}

/// Async disk cache for avatars, image attachments, stickers, and downloaded files.
#[derive(Clone)]
pub struct MediaCache {
    base_dir: PathBuf,
    client: Arc<std::sync::RwLock<reqwest::Client>>,
    streaming_client: Arc<std::sync::RwLock<reqwest::Client>>,
    in_flight: Arc<Mutex<HashMap<String, Weak<Mutex<()>>>>>,
    temp_seq: Arc<AtomicU64>,
}

impl MediaCache {
    /// Creates a media cache rooted at `base_dir` with a default `reqwest::Client`.
    pub fn new(base_dir: impl Into<PathBuf>) -> Result<Self> {
        Self::new_with_proxy(base_dir, None)
    }

    /// Creates a media cache rooted at `base_dir` configured with an optional HTTP/HTTPS/SOCKS proxy.
    pub fn new_with_proxy(base_dir: impl Into<PathBuf>, proxy_url: Option<&str>) -> Result<Self> {
        let client = build_media_client(proxy_url)?;
        let streaming_client = build_streaming_media_client(proxy_url)?;
        Self::with_clients(base_dir, client, streaming_client)
    }

    /// Creates a media cache rooted at `base_dir` using a caller-provided `reqwest::Client`.
    pub fn with_client(base_dir: impl Into<PathBuf>, client: reqwest::Client) -> Result<Self> {
        Self::with_clients(base_dir, client.clone(), client)
    }

    fn with_clients(
        base_dir: impl Into<PathBuf>,
        client: reqwest::Client,
        streaming_client: reqwest::Client,
    ) -> Result<Self> {
        let base_dir = base_dir.into();
        std::fs::create_dir_all(&base_dir)?;
        Ok(Self {
            base_dir,
            client: Arc::new(std::sync::RwLock::new(client)),
            streaming_client: Arc::new(std::sync::RwLock::new(streaming_client)),
            in_flight: Arc::new(Mutex::new(HashMap::new())),
            temp_seq: Arc::new(AtomicU64::new(1)),
        })
    }

    /// Creates a media cache in the default `%LOCALAPPDATA%\ZaloRust\cache\` directory.
    pub fn default_cache() -> Result<Self> {
        Self::new(media_cache_dir()?)
    }

    /// Rebuilds and atomically swaps the underlying HTTP clients with `proxy_url`.
    /// Passing `None` or whitespace clears any active proxy.
    pub fn set_proxy(&self, proxy_url: Option<&str>) -> Result<()> {
        let next_client = build_media_client(proxy_url)?;
        let next_streaming = build_streaming_media_client(proxy_url)?;
        {
            let mut guard = self
                .client
                .write()
                .map_err(|err| StoreError::LockPoisoned(err.to_string()))?;
            *guard = next_client;
        }
        let mut stream_guard = self
            .streaming_client
            .write()
            .map_err(|err| StoreError::LockPoisoned(err.to_string()))?;
        *stream_guard = next_streaming;
        Ok(())
    }

    fn current_client(&self) -> Result<reqwest::Client> {
        let guard = self
            .client
            .read()
            .map_err(|err| StoreError::LockPoisoned(err.to_string()))?;
        Ok(guard.clone())
    }

    fn current_streaming_client(&self) -> Result<reqwest::Client> {
        let guard = self
            .streaming_client
            .read()
            .map_err(|err| StoreError::LockPoisoned(err.to_string()))?;
        Ok(guard.clone())
    }

    /// Returns the root cache directory on disk.
    pub fn base_dir(&self) -> &Path {
        &self.base_dir
    }

    /// Returns the deterministic disk path where `url` is stored.
    pub fn cached_path(&self, url: &str) -> PathBuf {
        self.base_dir.join(url_cache_key(url))
    }

    /// Returns `true` if `url` already has a non-empty cached file on disk.
    pub fn is_cached(&self, url: &str) -> bool {
        std::fs::metadata(self.cached_path(url)).is_ok_and(|m| m.is_file() && m.len() > 0)
    }

    /// Atomically writes `bytes` into the cache entry for `url` and returns the cached path.
    pub fn put_bytes(&self, url: &str, bytes: &[u8]) -> Result<PathBuf> {
        if url.trim().is_empty() {
            return Err(StoreError::InvalidUrl(url.to_string()));
        }
        let dest = self.cached_path(url);
        ensure_parent_dir(&dest)?;
        let tmp_path = self.prepare_temp_path_sync(&dest);
        if let Err(err) = std::fs::write(&tmp_path, bytes) {
            let _ = std::fs::remove_file(&tmp_path);
            return Err(err.into());
        }
        if let Err(err) = std::fs::rename(&tmp_path, &dest) {
            let _ = std::fs::remove_file(&tmp_path);
            return Err(err.into());
        }
        Ok(dest)
    }

    /// Removes any cached disk entry for `url` under its per-key lock, ignoring missing files.
    pub async fn invalidate(&self, url: &str) {
        if url.trim().is_empty() {
            return;
        }
        let key = url_cache_key(url);
        let key_lock = self.acquire_key_lock(&key).await;
        let _guard = key_lock.lock().await;
        let path = self.cached_path(url);
        if let Err(err) = tokio::fs::remove_file(&path).await
            && err.kind() != ErrorKind::NotFound
        {
            tracing::warn!(
                path = %path.display(),
                error = %err,
                "failed to remove invalidated cache entry"
            );
        }
    }

    /// Reads non-empty cached bytes for `url` if present on disk, refreshing mtime for LRU tracking.
    /// Deletes poisoned 0-byte files instead of serving empty cache hits.
    pub async fn get_cached_bytes(&self, url: &str) -> Option<Vec<u8>> {
        let path = self.cached_path(url);
        let bytes = tokio::fs::read(&path).await.ok()?;
        if bytes.is_empty() {
            let _ = tokio::fs::remove_file(&path).await;
            return None;
        }
        touch_mtime(&path);
        Some(bytes)
    }

    /// Returns cached bytes for `url`, or fetches over HTTP and atomically caches them on disk.
    pub async fn fetch_or_cached(&self, url: &str, referer: Option<&str>) -> Result<Vec<u8>> {
        validate_http_url(url)?;

        if let Some(bytes) = self.get_cached_bytes(url).await {
            return Ok(bytes);
        }

        let key = url_cache_key(url);
        let key_lock = self.acquire_key_lock(&key).await;
        let _guard = key_lock.lock().await;

        if let Some(bytes) = self.get_cached_bytes(url).await {
            return Ok(bytes);
        }

        let client = self.current_client()?;
        let mut req = client.get(url);
        if let Some(ref_header) = referer.filter(|s| !s.is_empty()) {
            req = req.header(reqwest::header::REFERER, ref_header);
        }

        let response = req.send().await?;
        let status = response.status();
        if !status.is_success() {
            return Err(StoreError::HttpStatus {
                url: url.to_string(),
                status: status.as_u16(),
            });
        }

        let bytes = response.bytes().await?.to_vec();
        if bytes.is_empty() {
            return Err(StoreError::HttpStatus {
                url: url.to_string(),
                status: 204,
            });
        }
        let dest = self.cached_path(url);
        self.write_atomic_async(&dest, &bytes).await?;
        Ok(bytes)
    }

    /// Ensures `url` is cached on disk (streaming directly to disk without full RAM buffering) and returns its path.
    pub async fn fetch_to_path_or_cached(&self, url: &str) -> Result<PathBuf> {
        validate_http_url(url)?;

        let dest = self.cached_path(url);
        if cached_non_empty_len(&dest).await.is_some() {
            touch_mtime(&dest);
            return Ok(dest);
        }

        let key = url_cache_key(url);
        let key_lock = self.acquire_key_lock(&key).await;
        let _guard = key_lock.lock().await;

        if cached_non_empty_len(&dest).await.is_some() {
            touch_mtime(&dest);
            return Ok(dest);
        }

        self.download_streaming_atomic(url, &dest, &|_, _| {}, None)
            .await?;
        Ok(dest)
    }

    /// Streams `url` (or copies from disk cache) atomically to `dest_path` using Zalo's Referer.
    pub async fn save_user_download(&self, url: &str, dest_path: &Path) -> Result<()> {
        self.save_user_download_with_progress(url, dest_path, |_, _| {})
            .await?;
        Ok(())
    }

    /// Streams `url` (or copies from disk cache) atomically to `dest_path`, invoking `on_progress(downloaded_bytes, total_bytes)`.
    pub async fn save_user_download_with_progress<F>(
        &self,
        url: &str,
        dest_path: &Path,
        on_progress: F,
    ) -> Result<PathBuf>
    where
        F: Fn(u64, Option<u64>) + Send + Sync,
    {
        self.save_user_download_with_progress_cancel(url, dest_path, on_progress, None)
            .await
    }

    /// Streams `url` (or copies from disk cache) atomically to `dest_path`, invoking
    /// `on_progress(downloaded_bytes, total_bytes)` and aborting with [`StoreError::Cancelled`]
    /// when `cancel` becomes `true`.
    pub async fn save_user_download_with_progress_cancel<F>(
        &self,
        url: &str,
        dest_path: &Path,
        on_progress: F,
        cancel: Option<Arc<AtomicBool>>,
    ) -> Result<PathBuf>
    where
        F: Fn(u64, Option<u64>) + Send + Sync,
    {
        if is_cancelled(cancel.as_deref()) {
            return Err(StoreError::Cancelled);
        }
        validate_http_url(url)?;
        ensure_parent_dir(dest_path)?;

        let cached = self.cached_path(url);
        if let Some(len) = cached_non_empty_len(&cached).await {
            if is_cancelled(cancel.as_deref()) {
                return Err(StoreError::Cancelled);
            }
            touch_mtime(&cached);
            let tmp_path = self.prepare_temp_path(dest_path).await?;
            if let Err(err) = tokio::fs::copy(&cached, &tmp_path).await {
                let _ = tokio::fs::remove_file(&tmp_path).await;
                return Err(err.into());
            }
            if is_cancelled(cancel.as_deref()) {
                let _ = tokio::fs::remove_file(&tmp_path).await;
                return Err(StoreError::Cancelled);
            }
            if let Err(err) = tokio::fs::rename(&tmp_path, dest_path).await {
                let _ = tokio::fs::remove_file(&tmp_path).await;
                return Err(err.into());
            }
            on_progress(len, Some(len));
            return Ok(dest_path.to_path_buf());
        }

        self.download_streaming_atomic(url, dest_path, &on_progress, cancel.as_deref())
            .await?;
        Ok(dest_path.to_path_buf())
    }

    /// Streams `url` to `dest_path` using a sibling `<dest_path>.part` file with HTTP `Range`
    /// resume, speed/ETA reporting, cooperative pause (retaining `.part`), and cancel (deleting `.part`).
    pub async fn save_user_download_resumable<F>(
        &self,
        url: &str,
        dest_path: &Path,
        on_progress: F,
        control: DownloadControl,
    ) -> Result<DownloadOutcome>
    where
        F: Fn(DownloadProgressInfo) + Send + Sync,
    {
        let part_path = part_path_for(dest_path);
        if control.cancel.load(Ordering::Acquire) {
            let _ = tokio::fs::remove_file(&part_path).await;
            return Err(StoreError::Cancelled);
        }

        validate_http_url(url)?;
        ensure_parent_dir(dest_path)?;

        let cached = self.cached_path(url);
        if let Some(len) = cached_non_empty_len(&cached).await {
            if control.pause.load(Ordering::Acquire) {
                on_progress(DownloadProgressInfo {
                    downloaded_bytes: 0,
                    total_bytes: Some(len),
                    bytes_per_sec: 0,
                    eta_secs: None,
                    paused: true,
                });
                return Ok(DownloadOutcome::Paused {
                    part_path,
                    downloaded_bytes: 0,
                    total_bytes: Some(len),
                });
            }
            touch_mtime(&cached);
            let tmp_path = self.prepare_temp_path(dest_path).await?;
            if let Err(err) = tokio::fs::copy(&cached, &tmp_path).await {
                let _ = tokio::fs::remove_file(&tmp_path).await;
                return Err(err.into());
            }
            if control.cancel.load(Ordering::Acquire) {
                let _ = tokio::fs::remove_file(&tmp_path).await;
                let _ = tokio::fs::remove_file(&part_path).await;
                return Err(StoreError::Cancelled);
            }
            if let Err(err) = tokio::fs::rename(&tmp_path, dest_path).await {
                let _ = tokio::fs::remove_file(&tmp_path).await;
                return Err(err.into());
            }
            let _ = tokio::fs::remove_file(&part_path).await;
            on_progress(DownloadProgressInfo {
                downloaded_bytes: len,
                total_bytes: Some(len),
                bytes_per_sec: 0,
                eta_secs: Some(0),
                paused: false,
            });
            return Ok(DownloadOutcome::Completed(dest_path.to_path_buf()));
        }

        let existing_offset = tokio::fs::metadata(&part_path)
            .await
            .ok()
            .filter(|m| m.is_file())
            .map(|m| m.len())
            .unwrap_or(0);

        if control.pause.load(Ordering::Acquire) {
            on_progress(DownloadProgressInfo {
                downloaded_bytes: existing_offset,
                total_bytes: None,
                bytes_per_sec: 0,
                eta_secs: None,
                paused: true,
            });
            return Ok(DownloadOutcome::Paused {
                part_path,
                downloaded_bytes: existing_offset,
                total_bytes: None,
            });
        }

        let client = self.current_streaming_client()?;
        let mut req = client.get(url).header(reqwest::header::REFERER, ZALO_REFERER);
        if existing_offset > 0 {
            req = req.header(reqwest::header::RANGE, format!("bytes={existing_offset}-"));
        }

        let mut response = match await_with_control(req.send(), &control).await {
            ControlOutcome::Ready(res) => res?,
            ControlOutcome::Cancelled => {
                let _ = tokio::fs::remove_file(&part_path).await;
                return Err(StoreError::Cancelled);
            }
            ControlOutcome::Paused => {
                on_progress(DownloadProgressInfo {
                    downloaded_bytes: existing_offset,
                    total_bytes: None,
                    bytes_per_sec: 0,
                    eta_secs: None,
                    paused: true,
                });
                return Ok(DownloadOutcome::Paused {
                    part_path,
                    downloaded_bytes: existing_offset,
                    total_bytes: None,
                });
            }
        };

        let status = response.status();
        let content_range_header = response
            .headers()
            .get(reqwest::header::CONTENT_RANGE)
            .and_then(|v| v.to_str().ok())
            .map(str::to_string);

        if status == reqwest::StatusCode::RANGE_NOT_SATISFIABLE
            && existing_offset > 0
            && content_range_header
                .as_deref()
                .and_then(parse_content_range_total)
                == Some(existing_offset)
        {
            tokio::fs::rename(&part_path, dest_path).await?;
            on_progress(DownloadProgressInfo {
                downloaded_bytes: existing_offset,
                total_bytes: Some(existing_offset),
                bytes_per_sec: 0,
                eta_secs: Some(0),
                paused: false,
            });
            return Ok(DownloadOutcome::Completed(dest_path.to_path_buf()));
        }

        if !status.is_success() {
            return Err(StoreError::HttpStatus {
                url: url.to_string(),
                status: status.as_u16(),
            });
        }

        let (mut file, mut downloaded_bytes, total_bytes) =
            if status == reqwest::StatusCode::PARTIAL_CONTENT && existing_offset > 0 {
                let mut f = tokio::fs::OpenOptions::new()
                    .create(true)
                    .write(true)
                    .truncate(false)
                    .open(&part_path)
                    .await?;
                f.seek(SeekFrom::Start(existing_offset)).await?;
                f.set_len(existing_offset).await?;
                let total = content_range_header
                    .as_deref()
                    .and_then(parse_content_range_total)
                    .or_else(|| {
                        response
                            .content_length()
                            .map(|cl| existing_offset.saturating_add(cl))
                    });
                (f, existing_offset, total)
            } else {
                let f = tokio::fs::File::create(&part_path).await?;
                (f, 0u64, response.content_length())
            };

        let started_at = Instant::now();
        let mut session_downloaded: u64 = 0;

        loop {
            if control.cancel.load(Ordering::Acquire) {
                drop(file.into_std().await);
                let _ = tokio::fs::remove_file(&part_path).await;
                return Err(StoreError::Cancelled);
            }
            if control.pause.load(Ordering::Acquire) {
                file.flush().await?;
                drop(file.into_std().await);
                let (bytes_per_sec, eta_secs) =
                    compute_speed_eta(session_downloaded, started_at, downloaded_bytes, total_bytes);
                on_progress(DownloadProgressInfo {
                    downloaded_bytes,
                    total_bytes,
                    bytes_per_sec,
                    eta_secs,
                    paused: true,
                });
                return Ok(DownloadOutcome::Paused {
                    part_path,
                    downloaded_bytes,
                    total_bytes,
                });
            }

            let chunk_opt = match await_with_control(response.chunk(), &control).await {
                ControlOutcome::Ready(res) => match res {
                    Ok(opt) => opt,
                    Err(err) => {
                        let _ = file.flush().await;
                        drop(file.into_std().await);
                        return Err(err.into());
                    }
                },
                ControlOutcome::Cancelled => {
                    drop(file.into_std().await);
                    let _ = tokio::fs::remove_file(&part_path).await;
                    return Err(StoreError::Cancelled);
                }
                ControlOutcome::Paused => {
                    file.flush().await?;
                    drop(file.into_std().await);
                    let (bytes_per_sec, eta_secs) = compute_speed_eta(
                        session_downloaded,
                        started_at,
                        downloaded_bytes,
                        total_bytes,
                    );
                    on_progress(DownloadProgressInfo {
                        downloaded_bytes,
                        total_bytes,
                        bytes_per_sec,
                        eta_secs,
                        paused: true,
                    });
                    return Ok(DownloadOutcome::Paused {
                        part_path,
                        downloaded_bytes,
                        total_bytes,
                    });
                }
            };

            let Some(chunk) = chunk_opt else {
                break;
            };

            if control.cancel.load(Ordering::Acquire) {
                drop(file.into_std().await);
                let _ = tokio::fs::remove_file(&part_path).await;
                return Err(StoreError::Cancelled);
            }

            if let Err(err) = file.write_all(&chunk).await {
                drop(file.into_std().await);
                return Err(err.into());
            }

            let len = chunk.len() as u64;
            downloaded_bytes = downloaded_bytes.saturating_add(len);
            session_downloaded = session_downloaded.saturating_add(len);
            let (bytes_per_sec, eta_secs) =
                compute_speed_eta(session_downloaded, started_at, downloaded_bytes, total_bytes);
            on_progress(DownloadProgressInfo {
                downloaded_bytes,
                total_bytes,
                bytes_per_sec,
                eta_secs,
                paused: false,
            });
        }

        if control.cancel.load(Ordering::Acquire) {
            drop(file.into_std().await);
            let _ = tokio::fs::remove_file(&part_path).await;
            return Err(StoreError::Cancelled);
        }

        file.flush().await?;
        drop(file.into_std().await);
        tokio::fs::rename(&part_path, dest_path).await?;
        if session_downloaded == 0 {
            on_progress(DownloadProgressInfo {
                downloaded_bytes,
                total_bytes: total_bytes.or(Some(downloaded_bytes)),
                bytes_per_sec: 0,
                eta_secs: Some(0),
                paused: false,
            });
        }
        Ok(DownloadOutcome::Completed(dest_path.to_path_buf()))
    }

    async fn download_streaming_atomic<F>(
        &self,
        url: &str,
        dest: &Path,
        on_progress: &F,
        cancel: Option<&AtomicBool>,
    ) -> Result<()>
    where
        F: Fn(u64, Option<u64>) + Send + Sync,
    {
        if is_cancelled(cancel) {
            return Err(StoreError::Cancelled);
        }

        let client = self.current_client()?;
        let send_fut = client
            .get(url)
            .header(reqwest::header::REFERER, ZALO_REFERER)
            .send();
        let mut response = await_cancellable(send_fut, cancel).await??;
        let status = response.status();
        if !status.is_success() {
            return Err(StoreError::HttpStatus {
                url: url.to_string(),
                status: status.as_u16(),
            });
        }

        if is_cancelled(cancel) {
            return Err(StoreError::Cancelled);
        }

        let tmp_path = self.prepare_temp_path(dest).await?;
        if let Err(err) =
            stream_response_to_file(&mut response, &tmp_path, on_progress, cancel).await
        {
            let _ = tokio::fs::remove_file(&tmp_path).await;
            return Err(err);
        }
        if is_cancelled(cancel) {
            let _ = tokio::fs::remove_file(&tmp_path).await;
            return Err(StoreError::Cancelled);
        }
        if let Err(err) = tokio::fs::rename(&tmp_path, dest).await {
            let _ = tokio::fs::remove_file(&tmp_path).await;
            return Err(err.into());
        }
        Ok(())
    }

    /// Returns total disk usage in bytes of all cached files in `base_dir` (recursively).
    pub fn cache_size_bytes(&self) -> u64 {
        let mut total: u64 = 0;
        let mut dirs = vec![self.base_dir.clone()];
        while let Some(dir) = dirs.pop() {
            let Ok(entries) = std::fs::read_dir(&dir) else {
                continue;
            };
            for entry in entries.flatten() {
                if is_ignored_cache_name(&entry.file_name()) {
                    continue;
                }
                let Ok(meta) = entry.metadata() else {
                    continue;
                };
                if meta.is_dir() {
                    dirs.push(entry.path());
                } else if meta.is_file() {
                    total = total.saturating_add(meta.len());
                }
            }
        }
        total
    }

    /// Recursively removes all cached files, `*.tmp` staging files, and empty subdirectories
    /// from `base_dir`, returning bytes reclaimed.
    pub fn clear_cache(&self) -> Result<u64> {
        if !self.base_dir.exists() {
            return Ok(0);
        }
        clear_cache_dir_recursive(&self.base_dir, false)
    }

    /// Computes per-category byte and file totals across cached files in `base_dir`,
    /// ignoring hidden dotfiles (`.*`) and temporary staging files (`*.tmp`).
    pub fn cache_stats_by_category(&self) -> Result<CacheCategoryStats> {
        let mut stats = CacheCategoryStats::default();
        self.visit_cache_files(|_, len, cat| {
            match cat {
                CacheCategory::ImagesVideo => {
                    stats.images_video_bytes = stats.images_video_bytes.saturating_add(len);
                    stats.images_video_files += 1;
                }
                CacheCategory::Stickers => {
                    stats.stickers_bytes = stats.stickers_bytes.saturating_add(len);
                    stats.stickers_files += 1;
                }
                CacheCategory::Voice => {
                    stats.voice_bytes = stats.voice_bytes.saturating_add(len);
                    stats.voice_files += 1;
                }
                CacheCategory::Other => {
                    stats.other_bytes = stats.other_bytes.saturating_add(len);
                    stats.other_files += 1;
                }
            }
            Ok(())
        })?;
        Ok(stats)
    }

    /// Removes all cached files in `base_dir` matching `cat` (ignoring `.*` and `*.tmp` files),
    /// returning the reclaimed byte count.
    pub fn clear_cache_category(&self, cat: CacheCategory) -> Result<u64> {
        let mut removed_bytes: u64 = 0;
        self.visit_cache_files(|path, len, file_cat| {
            if file_cat != cat {
                return Ok(());
            }
            match std::fs::remove_file(path) {
                Ok(()) => removed_bytes = removed_bytes.saturating_add(len),
                Err(err) if err.kind() == ErrorKind::NotFound => {}
                Err(err) => return Err(err.into()),
            }
            Ok(())
        })?;
        Ok(removed_bytes)
    }

    fn visit_cache_files<F>(&self, mut visitor: F) -> Result<()>
    where
        F: FnMut(&Path, u64, CacheCategory) -> Result<()>,
    {
        let mut dirs = vec![self.base_dir.clone()];
        while let Some(dir) = dirs.pop() {
            let entries = match std::fs::read_dir(&dir) {
                Ok(dir) => dir,
                Err(err) if err.kind() == ErrorKind::NotFound => continue,
                Err(err) => return Err(err.into()),
            };

            for entry in entries {
                let entry = entry?;
                if is_ignored_cache_name(&entry.file_name()) {
                    continue;
                }
                let meta = match entry.metadata() {
                    Ok(m) => m,
                    Err(err) if err.kind() == ErrorKind::NotFound => continue,
                    Err(err) => return Err(err.into()),
                };
                let path = entry.path();
                if meta.is_dir() {
                    dirs.push(path);
                    continue;
                }
                if !meta.is_file() {
                    continue;
                }
                let cat = match classify_cached_file(&path) {
                    Ok(c) => c,
                    Err(err) if err.kind() == ErrorKind::NotFound => continue,
                    Err(err) => return Err(err.into()),
                };
                visitor(&path, meta.len(), cat)?;
            }
        }
        Ok(())
    }

    /// Recursively removes orphaned `*.tmp` files (>=300s old) and evicts LRU entries until usage is `<= max_bytes`.
    pub async fn prune_if_exceeds(&self, max_bytes: u64) -> Result<u64> {
        struct CachedEntry {
            path: PathBuf,
            len: u64,
            last_used: SystemTime,
        }

        let now = SystemTime::now();
        let mut files = Vec::new();
        let mut total_bytes: u64 = 0;
        let mut removed_bytes: u64 = 0;
        let mut dirs = vec![self.base_dir.clone()];

        while let Some(dir) = dirs.pop() {
            let mut entries = match tokio::fs::read_dir(&dir).await {
                Ok(dir) => dir,
                Err(err) if err.kind() == ErrorKind::NotFound => continue,
                Err(err) => return Err(err.into()),
            };

            while let Some(entry) = entries.next_entry().await? {
                let path = entry.path();
                let name = entry.file_name();

                let meta = match entry.metadata().await {
                    Ok(m) => m,
                    Err(err) if err.kind() == ErrorKind::NotFound => continue,
                    Err(err) => return Err(err.into()),
                };

                if meta.is_dir() {
                    if !is_dot_ignored_name(&name) {
                        dirs.push(path);
                    }
                    continue;
                }

                if !meta.is_file() {
                    continue;
                }

                let len = meta.len();
                if is_tmp_file_name(&name) {
                    if let Ok(mtime) = meta.modified()
                        && now
                            .duration_since(mtime)
                            .is_ok_and(|age| age >= ORPHAN_TMP_MAX_AGE)
                    {
                        match tokio::fs::remove_file(&path).await {
                            Ok(()) => removed_bytes = removed_bytes.saturating_add(len),
                            Err(err) if err.kind() == ErrorKind::NotFound => {}
                            Err(err) => return Err(err.into()),
                        }
                    }
                    continue;
                }

                if is_dot_ignored_name(&name) {
                    continue;
                }

                let last_used = meta
                    .modified()
                    .or_else(|_| meta.accessed())
                    .unwrap_or(SystemTime::UNIX_EPOCH);

                total_bytes = total_bytes.saturating_add(len);
                files.push(CachedEntry {
                    path,
                    len,
                    last_used,
                });
            }
        }

        if total_bytes <= max_bytes {
            return Ok(removed_bytes);
        }

        files.sort_by_key(|f| f.last_used);

        for file in files {
            if total_bytes <= max_bytes {
                break;
            }
            match tokio::fs::remove_file(&file.path).await {
                Ok(()) => {
                    total_bytes = total_bytes.saturating_sub(file.len);
                    removed_bytes = removed_bytes.saturating_add(file.len);
                }
                Err(err) if err.kind() == ErrorKind::NotFound => {}
                Err(err) => return Err(err.into()),
            }
        }

        Ok(removed_bytes)
    }

    /// Prunes expired in-flight lock entries and shrinks the tracking map's allocation.
    pub fn trim_memory(&self) {
        if let Ok(mut map) = self.in_flight.try_lock() {
            map.retain(|_, w| w.strong_count() > 0);
            map.shrink_to_fit();
        }
    }

    async fn acquire_key_lock(&self, key: &str) -> Arc<Mutex<()>> {
        let mut map = self.in_flight.lock().await;
        if map.len() > INFLIGHT_PRUNE_THRESHOLD {
            map.retain(|_, weak| weak.strong_count() > 0);
        }
        if let Some(existing) = map.get(key).and_then(Weak::upgrade) {
            return existing;
        }
        let lock = Arc::new(Mutex::new(()));
        map.insert(key.to_string(), Arc::downgrade(&lock));
        lock
    }

    fn prepare_temp_path_sync(&self, dest: &Path) -> PathBuf {
        let parent = dest
            .parent()
            .filter(|p| !p.as_os_str().is_empty())
            .unwrap_or(&self.base_dir);
        let file_name = dest
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("media");
        let seq = self.temp_seq.fetch_add(1, Ordering::Relaxed);
        parent.join(format!(".{file_name}.{}.{seq}.tmp", std::process::id()))
    }

    async fn prepare_temp_path(&self, dest: &Path) -> Result<PathBuf> {
        let tmp_path = self.prepare_temp_path_sync(dest);
        if let Some(parent) = tmp_path.parent() {
            tokio::fs::create_dir_all(parent).await?;
        }
        Ok(tmp_path)
    }

    async fn write_atomic_async(&self, dest: &Path, data: &[u8]) -> Result<()> {
        let tmp_path = self.prepare_temp_path(dest).await?;

        if let Err(err) = tokio::fs::write(&tmp_path, data).await {
            let _ = tokio::fs::remove_file(&tmp_path).await;
            return Err(err.into());
        }

        if let Err(err) = tokio::fs::rename(&tmp_path, dest).await {
            let _ = tokio::fs::remove_file(&tmp_path).await;
            return Err(err.into());
        }

        Ok(())
    }
}

enum ControlOutcome<T> {
    Ready(T),
    Cancelled,
    Paused,
}

async fn await_with_control<T, F>(fut: F, control: &DownloadControl) -> ControlOutcome<T>
where
    F: std::future::Future<Output = T>,
{
    if control.cancel.load(Ordering::Acquire) {
        return ControlOutcome::Cancelled;
    }
    if control.pause.load(Ordering::Acquire) {
        return ControlOutcome::Paused;
    }
    let mut fut = std::pin::pin!(fut);
    loop {
        match tokio::time::timeout(Duration::from_millis(50), &mut fut).await {
            Ok(res) => return ControlOutcome::Ready(res),
            Err(_) => {
                if control.cancel.load(Ordering::Acquire) {
                    return ControlOutcome::Cancelled;
                }
                if control.pause.load(Ordering::Acquire) {
                    return ControlOutcome::Paused;
                }
            }
        }
    }
}

fn part_path_for(dest_path: &Path) -> PathBuf {
    let mut os = dest_path.as_os_str().to_os_string();
    os.push(".part");
    PathBuf::from(os)
}

fn parse_content_range_total(header_val: &str) -> Option<u64> {
    let (_, total_part) = header_val.trim().rsplit_once('/')?;
    let total_str = total_part.trim();
    if total_str == "*" {
        return None;
    }
    total_str.parse::<u64>().ok()
}

fn compute_speed_eta(
    session_downloaded: u64,
    started_at: Instant,
    downloaded_bytes: u64,
    total_bytes: Option<u64>,
) -> (u64, Option<u64>) {
    let elapsed_secs = started_at.elapsed().as_secs_f64();
    let bytes_per_sec = if elapsed_secs >= 0.001 {
        (session_downloaded as f64 / elapsed_secs) as u64
    } else {
        0
    };
    let eta_secs = total_bytes.and_then(|tot| {
        let remaining = tot.saturating_sub(downloaded_bytes);
        if remaining == 0 {
            Some(0)
        } else if bytes_per_sec > 0 {
            Some(remaining.div_ceil(bytes_per_sec))
        } else {
            None
        }
    });
    (bytes_per_sec, eta_secs)
}

fn clear_cache_dir_recursive(dir: &Path, remove_if_empty: bool) -> Result<u64> {
    let entries = match std::fs::read_dir(dir) {
        Ok(entries) => entries,
        Err(err) if err.kind() == ErrorKind::NotFound => return Ok(0),
        Err(err) => return Err(err.into()),
    };

    let mut removed_bytes: u64 = 0;
    for entry in entries {
        let entry = entry?;
        let name = entry.file_name();
        if !is_tmp_file_name(&name) && is_dot_ignored_name(&name) {
            continue;
        }
        let meta = match entry.metadata() {
            Ok(m) => m,
            Err(err) if err.kind() == ErrorKind::NotFound => continue,
            Err(err) => return Err(err.into()),
        };
        let path = entry.path();
        if meta.is_dir() {
            removed_bytes = removed_bytes.saturating_add(clear_cache_dir_recursive(&path, true)?);
            continue;
        }
        if !meta.is_file() {
            continue;
        }
        let len = meta.len();
        match std::fs::remove_file(&path) {
            Ok(()) => removed_bytes = removed_bytes.saturating_add(len),
            Err(err) if err.kind() == ErrorKind::NotFound => {}
            Err(err) => return Err(err.into()),
        }
    }

    if remove_if_empty {
        match std::fs::remove_dir(dir) {
            Ok(()) => {}
            Err(err)
                if matches!(
                    err.kind(),
                    ErrorKind::NotFound | ErrorKind::DirectoryNotEmpty
                ) => {}
            Err(err) => return Err(err.into()),
        }
    }
    Ok(removed_bytes)
}

fn is_cancelled(cancel: Option<&AtomicBool>) -> bool {
    cancel.is_some_and(|flag| flag.load(Ordering::Acquire))
}

async fn await_cancellable<T, F>(fut: F, cancel: Option<&AtomicBool>) -> Result<T>
where
    F: std::future::Future<Output = T>,
{
    let Some(flag) = cancel else {
        return Ok(fut.await);
    };
    if flag.load(Ordering::Acquire) {
        return Err(StoreError::Cancelled);
    }
    let mut fut = std::pin::pin!(fut);
    loop {
        match tokio::time::timeout(Duration::from_millis(50), &mut fut).await {
            Ok(res) => return Ok(res),
            Err(_) => {
                if flag.load(Ordering::Acquire) {
                    return Err(StoreError::Cancelled);
                }
            }
        }
    }
}

async fn stream_response_to_file<F>(
    response: &mut reqwest::Response,
    tmp_path: &Path,
    on_progress: &F,
    cancel: Option<&AtomicBool>,
) -> Result<()>
where
    F: Fn(u64, Option<u64>) + Send + Sync,
{
    if is_cancelled(cancel) {
        return Err(StoreError::Cancelled);
    }
    let total = response.content_length();
    let mut downloaded: u64 = 0;
    let mut file = tokio::fs::File::create(tmp_path).await?;
    loop {
        if is_cancelled(cancel) {
            drop(file.into_std().await);
            return Err(StoreError::Cancelled);
        }
        let chunk_opt = match await_cancellable(response.chunk(), cancel).await {
            Ok(res) => res?,
            Err(err) => {
                drop(file.into_std().await);
                return Err(err);
            }
        };
        let Some(chunk) = chunk_opt else {
            break;
        };
        if is_cancelled(cancel) {
            drop(file.into_std().await);
            return Err(StoreError::Cancelled);
        }
        if let Err(err) = file.write_all(&chunk).await {
            drop(file.into_std().await);
            return Err(err.into());
        }
        downloaded = downloaded.saturating_add(chunk.len() as u64);
        on_progress(downloaded, total);
    }
    if is_cancelled(cancel) {
        drop(file.into_std().await);
        return Err(StoreError::Cancelled);
    }
    file.flush().await?;
    drop(file.into_std().await);
    if downloaded == 0 {
        let _ = tokio::fs::remove_file(tmp_path).await;
        return Err(StoreError::HttpStatus {
            url: response.url().to_string(),
            status: 204,
        });
    }
    Ok(())
}

async fn cached_non_empty_len(path: &Path) -> Option<u64> {
    let meta = tokio::fs::metadata(path).await.ok()?;
    if !meta.is_file() {
        return None;
    }
    let len = meta.len();
    if len == 0 {
        let _ = tokio::fs::remove_file(path).await;
        return None;
    }
    Some(len)
}

fn touch_mtime(path: &Path) {
    // Write access grants FILE_WRITE_ATTRIBUTES on Windows NTFS without truncating the cached file.
    if let Ok(file) = std::fs::OpenOptions::new().write(true).open(path) {
        let _ = file.set_modified(SystemTime::now());
    }
}

fn is_tmp_file_name(name: &std::ffi::OsStr) -> bool {
    name.to_str().is_some_and(|n| n.ends_with(".tmp"))
}

fn is_dot_ignored_name(name: &std::ffi::OsStr) -> bool {
    name.to_str().is_some_and(|n| n.starts_with('.'))
}

fn is_ignored_cache_name(name: &std::ffi::OsStr) -> bool {
    is_dot_ignored_name(name) || is_tmp_file_name(name)
}

fn classify_cached_file(path: &Path) -> std::io::Result<CacheCategory> {
    let mut buf = [0u8; 32];
    let mut filled = 0usize;
    {
        let mut file = std::fs::File::open(path)?;
        while filled < buf.len() {
            match file.read(&mut buf[filled..]) {
                Ok(0) => break,
                Ok(n) => filled += n,
                Err(err) if err.kind() == ErrorKind::Interrupted => continue,
                Err(err) => return Err(err),
            }
        }
    }
    Ok(classify_magic_bytes(&buf[..filled]))
}

fn classify_magic_bytes(header: &[u8]) -> CacheCategory {
    if header.is_empty() {
        return CacheCategory::Other;
    }

    // Check JPEG before 0xFF frame-sync audio headers.
    if header.len() >= 3 && header[0] == 0xFF && header[1] == 0xD8 && header[2] == 0xFF {
        return CacheCategory::ImagesVideo;
    }
    if header.starts_with(b"\x89PNG\r\n\x1a\n")
        || header.starts_with(b"GIF87a")
        || header.starts_with(b"GIF89a")
        || (header.len() >= 14 && header.starts_with(b"BM") && header[6..10] == [0, 0, 0, 0])
        || header.starts_with(b"II*\x00")
        || header.starts_with(b"MM\x00*")
        || header.starts_with(b"\x1A\x45\xDF\xA3")
        || header.starts_with(b"FLV\x01")
    {
        return CacheCategory::ImagesVideo;
    }

    if header.len() >= 12 && header.starts_with(b"RIFF") {
        match &header[8..12] {
            b"WEBP" => return CacheCategory::Stickers,
            b"WAVE" => return CacheCategory::Voice,
            b"AVI " => return CacheCategory::ImagesVideo,
            _ => {}
        }
    }

    if header.len() >= 12 && &header[4..8] == b"ftyp" {
        return match &header[8..12] {
            b"M4A " | b"M4B " | b"M4P " | b"mp4a" => CacheCategory::Voice,
            _ => CacheCategory::ImagesVideo,
        };
    }

    if header.starts_with(b"#!AMR")
        || header.starts_with(b"OggS")
        || header.starts_with(b"fLaC")
        || header.starts_with(b"ID3")
        || header.starts_with(b"ADIF")
    {
        return CacheCategory::Voice;
    }
    if header.len() >= 2 && header[0] == 0xFF {
        let second = header[1];
        if (second & 0xF6) == 0xF0 || ((second & 0xE0) == 0xE0 && (second & 0x06) != 0x00) {
            return CacheCategory::Voice;
        }
    }

    CacheCategory::Other
}

fn validate_http_url(url: &str) -> Result<()> {
    let trimmed = url.trim();
    if trimmed.starts_with("https://") || trimmed.starts_with("http://") {
        Ok(())
    } else {
        Err(StoreError::InvalidUrl(url.to_string()))
    }
}

static MODEL_TEMP_SEQ: AtomicU64 = AtomicU64::new(1);

fn format_sha256_hex(digest: &[u8]) -> String {
    let mut out = String::with_capacity(digest.len() * 2);
    for byte in digest {
        let _ = write!(&mut out, "{byte:02x}");
    }
    out
}

fn unique_sibling_temp_path(dest: &Path) -> PathBuf {
    let parent = dest
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    let file_name = dest
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("model");
    let seq = MODEL_TEMP_SEQ.fetch_add(1, Ordering::Relaxed);
    let ts = SystemTime::now()
        .duration_since(SystemTime::UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    parent.join(format!(
        ".{file_name}.{}.{seq}.{ts}.tmp",
        std::process::id()
    ))
}

/// Streams `path` in 64 KiB chunks and returns whether its SHA-256 hex digest matches `expected_hex`.
pub fn verify_file_sha256(path: &Path, expected_hex: &str) -> Result<bool> {
    let expected = expected_hex.trim().to_ascii_lowercase();
    if expected.is_empty() {
        return Ok(false);
    }

    let mut file = std::fs::File::open(path)?;
    let mut hasher = Sha256::new();
    let mut buf = [0u8; 65_536];
    loop {
        match file.read(&mut buf) {
            Ok(0) => break,
            Ok(n) => hasher.update(&buf[..n]),
            Err(err) if err.kind() == ErrorKind::Interrupted => continue,
            Err(err) => return Err(err.into()),
        }
    }
    let digest = hasher.finalize();
    Ok(format_sha256_hex(&digest) == expected)
}

/// Downloads a model asset from `url` to `dest_path`, verifying byte length (when non-zero)
/// and SHA-256 digest before atomically moving it into place.
pub async fn download_verified_model_file<F>(
    url: &str,
    dest_path: &Path,
    expected_len: u64,
    expected_sha256: &str,
    on_progress: F,
) -> Result<PathBuf>
where
    F: Fn(u64, u64) + Send + Sync + 'static,
{
    let url = url.trim();
    validate_http_url(url)?;

    let expected_sha = expected_sha256.trim().to_ascii_lowercase();
    if expected_sha.is_empty() {
        return Err(StoreError::InvalidInput(
            "Expected SHA-256 hex digest must not be empty".to_string(),
        ));
    }

    if dest_path.is_file()
        && let Ok(meta) = std::fs::metadata(dest_path)
    {
        let actual_len = meta.len();
        if (expected_len == 0 || actual_len == expected_len)
            && verify_file_sha256(dest_path, &expected_sha).unwrap_or(false)
        {
            on_progress(actual_len, actual_len);
            return Ok(dest_path.to_path_buf());
        }
    }

    ensure_parent_dir(dest_path)?;

    zalo_proto::http::ensure_rustls_provider();
    let client = reqwest::Client::builder()
        .connect_timeout(Duration::from_secs(20))
        .read_timeout(Duration::from_secs(120))
        .user_agent("ZaloRust/1.0")
        .build()?;

    let mut resp = client.get(url).send().await?.error_for_status()?;
    let total = if expected_len > 0 {
        expected_len
    } else {
        resp.content_length().unwrap_or(0)
    };

    let tmp_path = unique_sibling_temp_path(dest_path);
    let mut file = tokio::fs::File::create(&tmp_path).await?;
    let stream_res: Result<(u64, String)> = async {
        let mut hasher = Sha256::new();
        let mut downloaded: u64 = 0;
        while let Some(chunk) = resp.chunk().await? {
            file.write_all(&chunk).await?;
            hasher.update(&chunk);
            downloaded = downloaded.saturating_add(chunk.len() as u64);
            on_progress(downloaded, total);
        }
        file.flush().await?;
        file.shutdown().await?;
        let digest = hasher.finalize();
        Ok((downloaded, format_sha256_hex(&digest)))
    }
    .await;

    drop(file.into_std().await);

    let (downloaded, actual_sha) = match stream_res {
        Ok(res) => res,
        Err(err) => {
            let _ = tokio::fs::remove_file(&tmp_path).await;
            return Err(err);
        }
    };

    if expected_len > 0 && downloaded != expected_len {
        let _ = tokio::fs::remove_file(&tmp_path).await;
        return Err(StoreError::Io(std::io::Error::new(
            ErrorKind::InvalidData,
            format!(
                "Downloaded model size mismatch for {}: expected {expected_len} bytes, got {downloaded} bytes",
                dest_path.display()
            ),
        )));
    }
    if actual_sha != expected_sha {
        let _ = tokio::fs::remove_file(&tmp_path).await;
        return Err(StoreError::Io(std::io::Error::new(
            ErrorKind::InvalidData,
            format!(
                "Downloaded model SHA-256 mismatch for {}: expected {expected_sha}, got {actual_sha}",
                dest_path.display()
            ),
        )));
    }

    if dest_path.exists()
        && let Err(err) = tokio::fs::remove_file(dest_path).await
        && err.kind() != ErrorKind::NotFound
    {
        let _ = tokio::fs::remove_file(&tmp_path).await;
        return Err(err.into());
    }
    if let Err(err) = tokio::fs::rename(&tmp_path, dest_path).await {
        let _ = tokio::fs::remove_file(&tmp_path).await;
        return Err(err.into());
    }

    Ok(dest_path.to_path_buf())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs::FileTimes;
    use std::io::{Read, Write};
    use std::net::TcpListener;
    use std::sync::atomic::AtomicUsize;

    fn temp_dir_for(label: &str) -> PathBuf {
        let seq = SystemTime::now()
            .duration_since(SystemTime::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        let dir = std::env::temp_dir().join(format!(
            "zalorust_cache_test_{label}_{}_{seq}",
            std::process::id()
        ));
        std::fs::create_dir_all(&dir).expect("create temp cache dir");
        dir
    }

    #[test]
    fn md5_cache_key_is_lowercase_hex() {
        assert_eq!(url_cache_key("hello"), "5d41402abc4b2a76b9719d911017c592");
    }

    #[test]
    fn cache_hit_miss_fetch_and_user_download_work() {
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .expect("tokio runtime");

        let dir = temp_dir_for("fetch");
        let cache = MediaCache::new(&dir).expect("init media cache");

        let listener = TcpListener::bind("127.0.0.1:0").expect("bind loopback");
        let addr = listener.local_addr().expect("local addr");
        let hit_counter = Arc::new(AtomicUsize::new(0));
        let counter_clone = Arc::clone(&hit_counter);
        let payload = b"PNG-BINARY-TEST-PAYLOAD".to_vec();
        let payload_clone = payload.clone();

        let server = std::thread::spawn(move || {
            for _ in 0..2 {
                let Ok((mut stream, _)) = listener.accept() else {
                    break;
                };
                counter_clone.fetch_add(1, Ordering::SeqCst);
                let mut buf = [0u8; 2048];
                let n = stream.read(&mut buf).unwrap_or(0);
                let req_text = String::from_utf8_lossy(&buf[..n]);
                let first_line = req_text.lines().next().unwrap_or("");
                if first_line.contains("/missing") {
                    let _ = stream.write_all(
                        b"HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
                    );
                } else {
                    assert!(
                        req_text.to_ascii_lowercase().contains("referer: https://chat.zalo.me/"),
                        "expected Referer header in request: {req_text}"
                    );
                    let header = format!(
                        "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                        payload_clone.len()
                    );
                    let _ = stream.write_all(header.as_bytes());
                    let _ = stream.write_all(&payload_clone);
                }
                let _ = stream.flush();
            }
        });

        rt.block_on(async {
            let url = format!("http://{addr}/avatar.png");
            assert_eq!(cache.get_cached_bytes(&url).await, None);

            let first = cache
                .fetch_or_cached(&url, Some("https://chat.zalo.me/"))
                .await
                .expect("fetch succeeds");
            assert_eq!(first, payload);
            assert_eq!(hit_counter.load(Ordering::SeqCst), 1);

            let second = cache
                .fetch_or_cached(&url, Some("https://chat.zalo.me/"))
                .await
                .expect("cache hit succeeds");
            assert_eq!(second, payload);
            assert_eq!(hit_counter.load(Ordering::SeqCst), 1);
            assert_eq!(cache.get_cached_bytes(&url).await.as_deref(), Some(payload.as_slice()));

            let download_dest = dir.join("downloads").join("avatar.png");
            cache
                .save_user_download(&url, &download_dest)
                .await
                .expect("save user download");
            assert_eq!(std::fs::read(&download_dest).expect("read download"), payload);

            let missing_url = format!("http://{addr}/missing");
            let err = cache
                .fetch_or_cached(&missing_url, None)
                .await
                .expect_err("404 returns error");
            assert!(matches!(err, StoreError::HttpStatus { status: 404, .. }));
            assert!(!cache.cached_path(&missing_url).exists());
        });

        server.join().expect("server thread");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn prune_if_exceeds_evicts_oldest_files_first() {
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .expect("tokio runtime");

        let dir = temp_dir_for("prune");
        let cache = MediaCache::new(&dir).expect("init media cache");

        let base_time = SystemTime::UNIX_EPOCH + Duration::from_secs(1_700_000_000);
        let old_file = dir.join("0001_old");
        let mid_file = dir.join("0002_mid");
        let new_file = dir.join("0003_new");
        let active_tmp = dir.join(".0004.tmp");

        let entries = [
            (&old_file, vec![b'a'; 100], base_time),
            (&mid_file, vec![b'b'; 100], base_time + Duration::from_secs(10)),
            (&new_file, vec![b'c'; 100], base_time + Duration::from_secs(20)),
        ];

        for (path, data, ts) in entries {
            let mut file = std::fs::File::create(path).expect("create file");
            file.write_all(&data).expect("write data");
            let times = FileTimes::new().set_accessed(ts).set_modified(ts);
            file.set_times(times).expect("set file times");
        }
        std::fs::write(&active_tmp, vec![b't'; 500]).expect("write tmp");

        rt.block_on(async {
            let removed = cache.prune_if_exceeds(150).await.expect("prune");
            assert_eq!(removed, 200);
            assert!(!old_file.exists());
            assert!(!mid_file.exists());
            assert!(new_file.exists());
            assert!(active_tmp.exists());

            let removed_none = cache.prune_if_exceeds(150).await.expect("no-op prune");
            assert_eq!(removed_none, 0);
        });

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn concurrent_fetch_deduplicates_in_flight_requests() {
        let rt = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .enable_all()
            .build()
            .expect("multi-thread runtime");

        let dir = temp_dir_for("dedup");
        let cache = MediaCache::new(&dir).expect("init media cache");

        let listener = TcpListener::bind("127.0.0.1:0").expect("bind loopback");
        let addr = listener.local_addr().expect("local addr");
        let hit_counter = Arc::new(AtomicUsize::new(0));
        let counter_clone = Arc::clone(&hit_counter);
        let payload = b"DEDUP-PAYLOAD".to_vec();
        let payload_clone = payload.clone();

        let server = std::thread::spawn(move || {
            if let Ok((mut stream, _)) = listener.accept() {
                counter_clone.fetch_add(1, Ordering::SeqCst);
                let mut buf = [0u8; 1024];
                let _ = stream.read(&mut buf);
                std::thread::sleep(Duration::from_millis(60));
                let header = format!(
                    "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                    payload_clone.len()
                );
                let _ = stream.write_all(header.as_bytes());
                let _ = stream.write_all(&payload_clone);
                let _ = stream.flush();
            }
        });

        let url = format!("http://{addr}/shared.png");
        let handle = rt.handle().clone();
        let (r1, r2) = std::thread::scope(|s| {
            let c1 = cache.clone();
            let c2 = cache.clone();
            let u1 = url.clone();
            let u2 = url.clone();
            let h1 = &handle;
            let h2 = &handle;
            let t1 = s.spawn(move || h1.block_on(c1.fetch_or_cached(&u1, None)));
            let t2 = s.spawn(move || h2.block_on(c2.fetch_or_cached(&u2, None)));
            (t1.join().expect("join 1"), t2.join().expect("join 2"))
        });

        assert_eq!(r1.expect("first fetch"), payload);
        assert_eq!(r2.expect("second fetch"), payload);
        assert_eq!(hit_counter.load(Ordering::SeqCst), 1);

        server.join().expect("server thread");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn save_user_download_streams_with_referer_when_uncached() {
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .expect("tokio runtime");

        let dir = temp_dir_for("stream_download");
        let cache = MediaCache::new(&dir).expect("init media cache");

        let listener = TcpListener::bind("127.0.0.1:0").expect("bind loopback");
        let addr = listener.local_addr().expect("local addr");
        let chunk_a = vec![b'X'; 4096];
        let chunk_b = vec![b'Y'; 4096];
        let mut expected = chunk_a.clone();
        expected.extend_from_slice(&chunk_b);

        let server = std::thread::spawn(move || {
            if let Ok((mut stream, _)) = listener.accept() {
                let mut buf = [0u8; 2048];
                let n = stream.read(&mut buf).unwrap_or(0);
                let req_text = String::from_utf8_lossy(&buf[..n]);
                assert!(
                    req_text
                        .to_ascii_lowercase()
                        .contains("referer: https://chat.zalo.me/"),
                    "expected Zalo Referer header in download request: {req_text}"
                );
                let header = format!(
                    "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                    chunk_a.len() + chunk_b.len()
                );
                let _ = stream.write_all(header.as_bytes());
                let _ = stream.write_all(&chunk_a);
                let _ = stream.flush();
                std::thread::sleep(Duration::from_millis(10));
                let _ = stream.write_all(&chunk_b);
                let _ = stream.flush();
            }
        });

        rt.block_on(async {
            let url = format!("http://{addr}/video.mp4");
            let dest = dir.join("downloads").join("video.mp4");
            cache
                .save_user_download(&url, &dest)
                .await
                .expect("streamed download succeeds");
            assert_eq!(std::fs::read(&dest).expect("read downloaded file"), expected);
            assert!(!cache.cached_path(&url).exists());
        });

        server.join().expect("server thread");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn cache_size_bytes_and_clear_cache_report_and_reclaim_bytes() {
        let dir = temp_dir_for("size_clear");
        let cache = MediaCache::new(&dir).expect("init media cache");

        std::fs::write(dir.join("aaa"), vec![1u8; 120]).expect("write aaa");
        std::fs::write(dir.join("bbb"), vec![2u8; 80]).expect("write bbb");
        std::fs::write(dir.join(".partial.tmp"), vec![3u8; 500]).expect("write tmp");
        std::fs::write(dir.join(".keep"), vec![5u8; 40]).expect("write dot keep");
        std::fs::create_dir_all(dir.join("retry").join("sub")).expect("create retry subdir");
        std::fs::write(dir.join("retry").join("sub").join("msg1.bin"), vec![4u8; 300])
            .expect("write retry file");
        std::fs::write(dir.join("retry").join(".nested.tmp"), vec![6u8; 50])
            .expect("write nested tmp");
        std::fs::create_dir_all(dir.join(".dotdir")).expect("create dotdir");
        std::fs::write(dir.join(".dotdir").join("ignored"), vec![7u8; 90])
            .expect("write dotdir file");

        assert_eq!(cache.cache_size_bytes(), 500);

        let cleared = cache.clear_cache().expect("clear cache");
        assert_eq!(cleared, 1050);
        assert_eq!(cache.cache_size_bytes(), 0);
        assert!(!dir.join("aaa").exists());
        assert!(!dir.join("bbb").exists());
        assert!(!dir.join(".partial.tmp").exists());
        assert!(!dir.join("retry").exists());
        assert!(dir.join(".keep").exists());
        assert!(dir.join(".dotdir").join("ignored").exists());

        let cleared_again = cache.clear_cache().expect("clear empty cache");
        assert_eq!(cleared_again, 0);

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn put_bytes_is_cached_and_lru_mtime_touch_works() {
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .expect("tokio runtime");

        let dir = temp_dir_for("lru_put");
        let cache = MediaCache::new(&dir).expect("init media cache");

        let url_a = "https://cdn.example/a.bin";
        let url_b = "https://cdn.example/b.bin";
        assert!(!cache.is_cached(url_a));
        assert!(cache.put_bytes("", b"x").is_err());

        let path_a = cache.put_bytes(url_a, &[b'A'; 100]).expect("put a");
        let path_b = cache.put_bytes(url_b, &[b'B'; 100]).expect("put b");
        assert!(cache.is_cached(url_a));
        assert!(cache.is_cached(url_b));

        // Backdate both files so A is older than B.
        let now = SystemTime::now();
        let old_a = now - Duration::from_secs(600);
        let old_b = now - Duration::from_secs(120);
        for (p, ts) in [(&path_a, old_a), (&path_b, old_b)] {
            let f = std::fs::OpenOptions::new().write(true).open(p).expect("open");
            f.set_modified(ts).expect("set modified");
        }

        // Orphaned tmp file >= 300s old should be pruned, recent tmp kept.
        let stale_tmp = dir.join(".orphan.tmp");
        let fresh_tmp = dir.join(".active.tmp");
        std::fs::write(&stale_tmp, vec![b'x'; 50]).expect("write stale tmp");
        std::fs::write(&fresh_tmp, vec![b'y'; 50]).expect("write fresh tmp");
        let f_stale = std::fs::OpenOptions::new()
            .write(true)
            .open(&stale_tmp)
            .expect("open stale");
        f_stale
            .set_modified(now - Duration::from_secs(305))
            .expect("set stale mtime");

        rt.block_on(async {
            // Cache hit on A updates its mtime so B becomes the oldest entry.
            let got = cache.get_cached_bytes(url_a).await.expect("hit a");
            assert_eq!(got.len(), 100);
            let mtime_a = std::fs::metadata(&path_a)
                .expect("meta a")
                .modified()
                .expect("mtime a");
            assert!(mtime_a > old_b);

            let reclaimed = cache.prune_if_exceeds(120).await.expect("prune lru");
            assert_eq!(reclaimed, 150); // 100 (b) + 50 (stale_tmp)
            assert!(cache.is_cached(url_a));
            assert!(!cache.is_cached(url_b));
            assert!(!stale_tmp.exists());
            assert!(fresh_tmp.exists());
        });

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn fetch_to_path_or_cached_streams_to_disk_and_hits_cache() {
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .expect("tokio runtime");

        let dir = temp_dir_for("stream_cache");
        let cache = MediaCache::new(&dir).expect("init media cache");

        let listener = TcpListener::bind("127.0.0.1:0").expect("bind loopback");
        let addr = listener.local_addr().expect("local addr");
        let hit_counter = Arc::new(AtomicUsize::new(0));
        let counter_clone = Arc::clone(&hit_counter);
        let chunk_a = vec![b'M'; 8192];
        let chunk_b = vec![b'N'; 8192];
        let mut expected = chunk_a.clone();
        expected.extend_from_slice(&chunk_b);

        let server = std::thread::spawn(move || {
            if let Ok((mut stream, _)) = listener.accept() {
                counter_clone.fetch_add(1, Ordering::SeqCst);
                let mut buf = [0u8; 2048];
                let _ = stream.read(&mut buf);
                let header = format!(
                    "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                    chunk_a.len() + chunk_b.len()
                );
                let _ = stream.write_all(header.as_bytes());
                let _ = stream.write_all(&chunk_a);
                let _ = stream.flush();
                std::thread::sleep(Duration::from_millis(10));
                let _ = stream.write_all(&chunk_b);
                let _ = stream.flush();
            }
        });

        rt.block_on(async {
            let url = format!("http://{addr}/movie.mp4");
            let first_path = cache
                .fetch_to_path_or_cached(&url)
                .await
                .expect("stream fetch to cache");
            assert_eq!(first_path, cache.cached_path(&url));
            assert_eq!(std::fs::read(&first_path).expect("read cached"), expected);
            assert_eq!(hit_counter.load(Ordering::SeqCst), 1);

            let old_ts = SystemTime::now() - Duration::from_secs(120);
            let f = std::fs::OpenOptions::new()
                .write(true)
                .open(&first_path)
                .expect("open cached");
            f.set_modified(old_ts).expect("backdate mtime");

            let second_path = cache
                .fetch_to_path_or_cached(&url)
                .await
                .expect("cache hit path");
            assert_eq!(second_path, first_path);
            assert_eq!(hit_counter.load(Ordering::SeqCst), 1);
            let touched_ts = std::fs::metadata(&second_path)
                .expect("meta")
                .modified()
                .expect("mtime");
            assert!(touched_ts > old_ts);
        });

        server.join().expect("server thread");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn save_user_download_with_progress_reports_streamed_and_cached_progress() {
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .expect("tokio runtime");

        let dir = temp_dir_for("progress_download");
        let cache = MediaCache::new(&dir).expect("init media cache");

        let listener = TcpListener::bind("127.0.0.1:0").expect("bind loopback");
        let addr = listener.local_addr().expect("local addr");
        let chunk_a = vec![b'A'; 4096];
        let chunk_b = vec![b'B'; 6144];
        let total_len = (chunk_a.len() + chunk_b.len()) as u64;
        let mut expected = chunk_a.clone();
        expected.extend_from_slice(&chunk_b);

        let server = std::thread::spawn(move || {
            if let Ok((mut stream, _)) = listener.accept() {
                let mut buf = [0u8; 2048];
                let n = stream.read(&mut buf).unwrap_or(0);
                let req_text = String::from_utf8_lossy(&buf[..n]);
                assert!(
                    req_text
                        .to_ascii_lowercase()
                        .contains("referer: https://chat.zalo.me/"),
                    "expected Referer header: {req_text}"
                );
                let header = format!(
                    "HTTP/1.1 200 OK\r\nContent-Length: {total_len}\r\nConnection: close\r\n\r\n"
                );
                let _ = stream.write_all(header.as_bytes());
                let _ = stream.write_all(&chunk_a);
                let _ = stream.flush();
                std::thread::sleep(Duration::from_millis(15));
                let _ = stream.write_all(&chunk_b);
                let _ = stream.flush();
            }
        });

        rt.block_on(async {
            type ProgressLog = Arc<std::sync::Mutex<Vec<(u64, Option<u64>)>>>;

            let url = format!("http://{addr}/bundle.zip");
            let dest = dir.join("downloads").join("bundle.zip");
            let events: ProgressLog = Arc::new(std::sync::Mutex::new(Vec::new()));
            let events_cb = Arc::clone(&events);

            let out_path = cache
                .save_user_download_with_progress(&url, &dest, move |done, total| {
                    events_cb.lock().expect("lock").push((done, total));
                })
                .await
                .expect("streamed download with progress");
            assert_eq!(out_path, dest);
            assert_eq!(std::fs::read(&dest).expect("read file"), expected);

            let recorded = events.lock().expect("lock").clone();
            assert!(!recorded.is_empty());
            assert_eq!(recorded.last().copied(), Some((total_len, Some(total_len))));
            assert!(recorded.windows(2).all(|w| w[0].0 <= w[1].0));

            // Cached download reports full progress from disk without hitting the server.
            let cached_url = "https://cdn.example/cached.bin";
            let cached_bytes = vec![b'C'; 2048];
            cache.put_bytes(cached_url, &cached_bytes).expect("seed cache");
            let cached_dest = dir.join("downloads").join("cached.bin");
            let cached_events: ProgressLog = Arc::new(std::sync::Mutex::new(Vec::new()));
            let cached_cb = Arc::clone(&cached_events);

            let cached_out = cache
                .save_user_download_with_progress(cached_url, &cached_dest, move |done, total| {
                    cached_cb.lock().expect("lock").push((done, total));
                })
                .await
                .expect("cached download with progress");
            assert_eq!(cached_out, cached_dest);
            assert_eq!(std::fs::read(&cached_dest).expect("read cached"), cached_bytes);
            assert_eq!(
                *cached_events.lock().expect("lock"),
                vec![(2048, Some(2048))]
            );
        });

        server.join().expect("server thread");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn save_user_download_with_progress_cancel_cleans_temp_file_and_returns_cancelled() {
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .expect("tokio runtime");

        let dir = temp_dir_for("cancel_download");
        let cache = MediaCache::new(&dir).expect("init media cache");

        let listener = TcpListener::bind("127.0.0.1:0").expect("bind loopback");
        let addr = listener.local_addr().expect("local addr");
        let chunk_a = vec![b'A'; 4096];
        let chunk_b = vec![b'B'; 4096];
        let total_len = (chunk_a.len() + chunk_b.len()) as u64;

        let server = std::thread::spawn(move || {
            if let Ok((mut stream, _)) = listener.accept() {
                let mut buf = [0u8; 2048];
                let _ = stream.read(&mut buf);
                let header = format!(
                    "HTTP/1.1 200 OK\r\nContent-Length: {total_len}\r\nConnection: close\r\n\r\n"
                );
                let _ = stream.write_all(header.as_bytes());
                let _ = stream.write_all(&chunk_a);
                let _ = stream.flush();
                std::thread::sleep(Duration::from_millis(250));
                let _ = stream.write_all(&chunk_b);
                let _ = stream.flush();
            }
        });

        rt.block_on(async {
            let downloads_dir = dir.join("downloads");
            let dest = downloads_dir.join("cancelled.bin");
            let url = format!("http://{addr}/cancelled.bin");

            // Mid-stream cancellation triggered after receiving first chunk.
            let cancel = Arc::new(AtomicBool::new(false));
            let cancel_cb = Arc::clone(&cancel);
            let err = cache
                .save_user_download_with_progress_cancel(
                    &url,
                    &dest,
                    move |done, _| {
                        if done > 0 {
                            cancel_cb.store(true, Ordering::Release);
                        }
                    },
                    Some(Arc::clone(&cancel)),
                )
                .await
                .expect_err("mid-stream download should cancel");
            assert!(matches!(err, StoreError::Cancelled));
            assert!(!dest.exists());
            let leftover_files: Vec<PathBuf> = std::fs::read_dir(&downloads_dir)
                .expect("read downloads dir")
                .filter_map(|e| e.ok().map(|entry| entry.path()))
                .collect();
            assert!(
                leftover_files.is_empty(),
                "expected temp staging files to be cleaned up, found: {leftover_files:?}"
            );

            // Cache-hit pre-cancellation skips file creation and returns Cancelled.
            let cached_url = "https://cdn.example/cached_cancel.bin";
            cache.put_bytes(cached_url, &[b'Z'; 1024]).expect("seed cache");
            let cached_dest = downloads_dir.join("cached_cancel.bin");
            let pre_cancel = Arc::new(AtomicBool::new(true));
            let cached_err = cache
                .save_user_download_with_progress_cancel(
                    cached_url,
                    &cached_dest,
                    |_, _| {},
                    Some(pre_cancel),
                )
                .await
                .expect_err("pre-cancelled download should return Cancelled");
            assert!(matches!(cached_err, StoreError::Cancelled));
            assert!(!cached_dest.exists());

            // Non-cancelled download succeeds with Some(false).
            let ok_flag = Arc::new(AtomicBool::new(false));
            let ok_dest = downloads_dir.join("cached_ok.bin");
            let ok_path = cache
                .save_user_download_with_progress_cancel(
                    cached_url,
                    &ok_dest,
                    |_, _| {},
                    Some(ok_flag),
                )
                .await
                .expect("download with cancel=false succeeds");
            assert_eq!(ok_path, ok_dest);
            assert_eq!(std::fs::read(&ok_dest).expect("read ok"), vec![b'Z'; 1024]);
        });

        server.join().expect("server thread");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn cache_stats_by_category_and_clear_cache_category_classify_deterministically() {
        let dir = temp_dir_for("category_stats");
        let cache = MediaCache::new(&dir).expect("init media cache");

        // ImagesVideo entries
        let mut jpeg = vec![0xFF, 0xD8, 0xFF, 0xE0];
        jpeg.extend_from_slice(&[0u8; 96]); // 100 bytes
        let mut png = b"\x89PNG\r\n\x1a\n".to_vec();
        png.extend_from_slice(&[1u8; 42]); // 50 bytes
        let mut mp4 = b"\x00\x00\x00\x18ftypmp42".to_vec();
        mp4.extend_from_slice(&[2u8; 88]); // 100 bytes
        let mut gif = b"GIF89a".to_vec();
        gif.extend_from_slice(&[3u8; 24]); // 30 bytes

        // Stickers (RIFF....WEBP)
        let mut webp = b"RIFF\x24\x00\x00\x00WEBPVP8 ".to_vec();
        webp.extend_from_slice(&[4u8; 64]); // 80 bytes

        // Voice entries
        let mut amr = b"#!AMR\n".to_vec();
        amr.extend_from_slice(&[5u8; 34]); // 40 bytes
        let mut ogg = b"OggS\x00\x02".to_vec();
        ogg.extend_from_slice(&[6u8; 54]); // 60 bytes
        let mut m4a = b"\x00\x00\x00\x18ftypM4A ".to_vec();
        m4a.extend_from_slice(&[7u8; 48]); // 60 bytes
        let mut wav = b"RIFF\x24\x00\x00\x00WAVEfmt ".to_vec();
        wav.extend_from_slice(&[8u8; 24]); // 40 bytes

        // Other entries
        let mut pdf = b"%PDF-1.7\n".to_vec();
        pdf.extend_from_slice(&[9u8; 81]); // 90 bytes
        let empty = Vec::new(); // 0 bytes

        cache.put_bytes("https://cdn.example/p.jpg", &jpeg).unwrap();
        cache.put_bytes("https://cdn.example/p.png", &png).unwrap();
        cache.put_bytes("https://cdn.example/v.mp4", &mp4).unwrap();
        cache.put_bytes("https://cdn.example/a.gif", &gif).unwrap();
        cache.put_bytes("https://cdn.example/s.webp", &webp).unwrap();
        cache.put_bytes("https://cdn.example/v.amr", &amr).unwrap();
        cache.put_bytes("https://cdn.example/v.ogg", &ogg).unwrap();
        cache.put_bytes("https://cdn.example/v.m4a", &m4a).unwrap();
        cache.put_bytes("https://cdn.example/v.wav", &wav).unwrap();
        cache.put_bytes("https://cdn.example/doc.pdf", &pdf).unwrap();
        cache.put_bytes("https://cdn.example/empty.bin", &empty).unwrap();

        // Ignored files must not be counted or removed.
        std::fs::write(dir.join(".partial.tmp"), vec![0u8; 500]).unwrap();
        std::fs::write(dir.join(".meta"), vec![0u8; 100]).unwrap();

        let stats = cache.cache_stats_by_category().expect("stats");
        assert_eq!(stats.images_video_files, 4);
        assert_eq!(stats.images_video_bytes, 280);
        assert_eq!(stats.stickers_files, 1);
        assert_eq!(stats.stickers_bytes, 80);
        assert_eq!(stats.voice_files, 4);
        assert_eq!(stats.voice_bytes, 200);
        assert_eq!(stats.other_files, 2);
        assert_eq!(stats.other_bytes, 90);
        assert_eq!(
            stats.images_video_bytes + stats.stickers_bytes + stats.voice_bytes + stats.other_bytes,
            cache.cache_size_bytes()
        );

        let cleared_voice = cache
            .clear_cache_category(CacheCategory::Voice)
            .expect("clear voice");
        assert_eq!(cleared_voice, 200);
        assert!(!cache.is_cached("https://cdn.example/v.amr"));
        assert!(!cache.is_cached("https://cdn.example/v.ogg"));
        assert!(!cache.is_cached("https://cdn.example/v.m4a"));
        assert!(!cache.is_cached("https://cdn.example/v.wav"));
        assert!(cache.is_cached("https://cdn.example/p.jpg"));
        assert!(cache.is_cached("https://cdn.example/s.webp"));
        assert!(cache.is_cached("https://cdn.example/doc.pdf"));
        assert!(dir.join(".partial.tmp").exists());
        assert!(dir.join(".meta").exists());

        let after_voice = cache.cache_stats_by_category().expect("stats after voice");
        assert_eq!(after_voice.voice_files, 0);
        assert_eq!(after_voice.voice_bytes, 0);
        assert_eq!(after_voice.images_video_files, 4);
        assert_eq!(after_voice.stickers_files, 1);
        assert_eq!(after_voice.other_files, 2);

        assert_eq!(
            cache
                .clear_cache_category(CacheCategory::Stickers)
                .expect("clear stickers"),
            80
        );
        assert_eq!(
            cache
                .clear_cache_category(CacheCategory::Stickers)
                .expect("clear empty stickers"),
            0
        );

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn build_media_client_and_set_proxy_routes_and_recovers_cleanly() {
        assert!(build_media_client(None).is_ok());
        assert!(build_media_client(Some("")).is_ok());
        assert!(build_media_client(Some("   \t ")).is_ok());
        assert!(build_media_client(Some("http://127.0.0.1:8888")).is_ok());
        assert!(build_media_client(Some("https://127.0.0.1:8443")).is_ok());
        assert!(build_media_client(Some("socks5://127.0.0.1:1080")).is_ok());
        assert!(build_media_client(Some("socks5h://127.0.0.1:1080")).is_ok());
        assert!(build_media_client(Some("://bad-proxy")).is_err());

        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .expect("tokio runtime");

        let dir = temp_dir_for("proxy_routing");
        let proxy_listener = TcpListener::bind("127.0.0.1:0").expect("bind proxy listener");
        let proxy_addr = proxy_listener.local_addr().expect("proxy addr");
        let origin_listener = TcpListener::bind("127.0.0.1:0").expect("bind origin listener");
        let origin_addr = origin_listener.local_addr().expect("origin addr");

        let proxy_hits = Arc::new(AtomicUsize::new(0));
        let proxy_hits_srv = Arc::clone(&proxy_hits);
        let proxied_payload = b"PROXIED-PNG-BYTES".to_vec();
        let proxied_payload_srv = proxied_payload.clone();

        let proxy_server = std::thread::spawn(move || {
            if let Ok((mut stream, _)) = proxy_listener.accept() {
                proxy_hits_srv.fetch_add(1, Ordering::SeqCst);
                let mut buf = [0u8; 2048];
                let n = stream.read(&mut buf).unwrap_or(0);
                let req_text = String::from_utf8_lossy(&buf[..n]);
                let first_line = req_text.lines().next().unwrap_or("");
                assert!(
                    first_line.starts_with("GET http://example.invalid/proxied.png "),
                    "expected absolute-URI proxy request, got: {first_line}"
                );
                let header = format!(
                    "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                    proxied_payload_srv.len()
                );
                let _ = stream.write_all(header.as_bytes());
                let _ = stream.write_all(&proxied_payload_srv);
                let _ = stream.flush();
            }
        });

        let origin_hits = Arc::new(AtomicUsize::new(0));
        let origin_hits_srv = Arc::clone(&origin_hits);
        let direct_payload = b"DIRECT-PNG-BYTES".to_vec();
        let direct_payload_srv = direct_payload.clone();

        let origin_server = std::thread::spawn(move || {
            if let Ok((mut stream, _)) = origin_listener.accept() {
                origin_hits_srv.fetch_add(1, Ordering::SeqCst);
                let mut buf = [0u8; 2048];
                let _ = stream.read(&mut buf);
                let header = format!(
                    "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                    direct_payload_srv.len()
                );
                let _ = stream.write_all(header.as_bytes());
                let _ = stream.write_all(&direct_payload_srv);
                let _ = stream.flush();
            }
        });

        let proxy_url = format!("http://{proxy_addr}");
        let cache = MediaCache::new_with_proxy(&dir, Some(&proxy_url)).expect("init proxied cache");
        let cache_clone = cache.clone();

        rt.block_on(async {
            let proxied_bytes = cache
                .fetch_or_cached("http://example.invalid/proxied.png", None)
                .await
                .expect("fetch through proxy");
            assert_eq!(proxied_bytes, proxied_payload);
            assert_eq!(proxy_hits.load(Ordering::SeqCst), 1);

            // Invalid proxy must error without replacing the working client.
            assert!(cache_clone.set_proxy(Some("://bad-proxy")).is_err());

            // Whitespace proxy clears routing so requests hit direct origin.
            cache_clone
                .set_proxy(Some("   "))
                .expect("clear proxy via whitespace");
            let direct_url = format!("http://{origin_addr}/direct.png");
            let direct_path = cache
                .fetch_to_path_or_cached(&direct_url)
                .await
                .expect("fetch directly after clearing proxy");
            let direct_bytes = std::fs::read(direct_path).expect("read direct cached file");
            assert_eq!(direct_bytes, direct_payload);
            assert_eq!(origin_hits.load(Ordering::SeqCst), 1);
        });

        proxy_server.join().expect("proxy thread");
        origin_server.join().expect("origin thread");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn save_user_download_resumable_pauses_resumes_206_and_cancels_cleanly() {
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .expect("tokio runtime");

        let dir = temp_dir_for("resumable_download");
        let cache = MediaCache::new(&dir).expect("init media cache");

        let listener = TcpListener::bind("127.0.0.1:0").expect("bind loopback");
        let addr = listener.local_addr().expect("local addr");

        let part1 = vec![b'P'; 4096];
        let part2 = vec![b'Q'; 4096];
        let mut full_payload = part1.clone();
        full_payload.extend_from_slice(&part2);
        let full_len = full_payload.len();
        let full_for_srv = full_payload.clone();

        let server = std::thread::spawn(move || {
            for _ in 0..3 {
                let Ok((mut stream, _)) = listener.accept() else {
                    break;
                };
                let mut buf = [0u8; 4096];
                let n = stream.read(&mut buf).unwrap_or(0);
                let req_text = String::from_utf8_lossy(&buf[..n]);
                let first_line = req_text.lines().next().unwrap_or("");
                let range_offset = req_text
                    .lines()
                    .find_map(|line| {
                        let lower = line.to_ascii_lowercase();
                        lower
                            .strip_prefix("range: bytes=")
                            .and_then(|rest| rest.trim().strip_suffix('-'))
                            .and_then(|num| num.parse::<usize>().ok())
                    });

                if first_line.contains("/cancel.bin") {
                    let header = format!(
                        "HTTP/1.1 200 OK\r\nContent-Length: {full_len}\r\nConnection: close\r\n\r\n"
                    );
                    let _ = stream.write_all(header.as_bytes());
                    let _ = stream.write_all(&full_for_srv[..2048]);
                    let _ = stream.flush();
                    std::thread::sleep(Duration::from_millis(200));
                    let _ = stream.write_all(&full_for_srv[2048..]);
                    let _ = stream.flush();
                } else if let Some(offset) = range_offset {
                    let slice = &full_for_srv[offset..];
                    let end = full_len - 1;
                    let header = format!(
                        "HTTP/1.1 206 Partial Content\r\nContent-Range: bytes {offset}-{end}/{full_len}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                        slice.len()
                    );
                    let _ = stream.write_all(header.as_bytes());
                    let _ = stream.write_all(slice);
                    let _ = stream.flush();
                } else {
                    let header = format!(
                        "HTTP/1.1 200 OK\r\nContent-Length: {full_len}\r\nConnection: close\r\n\r\n"
                    );
                    let _ = stream.write_all(header.as_bytes());
                    let _ = stream.write_all(&full_for_srv[..4096]);
                    let _ = stream.flush();
                    std::thread::sleep(Duration::from_millis(200));
                    let _ = stream.write_all(&full_for_srv[4096..]);
                    let _ = stream.flush();
                }
            }
        });

        rt.block_on(async {
            let downloads_dir = dir.join("downloads");
            let dest = downloads_dir.join("archive.bin");
            let url = format!("http://{addr}/archive.bin");
            let expected_part = part_path_for(&dest);

            // 1. Start download and pause after receiving the first chunk.
            let control_pause = DownloadControl::default();
            let pause_flag = Arc::clone(&control_pause.pause);
            let pause_events = Arc::new(std::sync::Mutex::new(Vec::new()));
            let pause_events_cb = Arc::clone(&pause_events);

            let paused = cache
                .save_user_download_resumable(
                    &url,
                    &dest,
                    move |info| {
                        pause_events_cb.lock().expect("lock").push(info);
                        if !info.paused && info.downloaded_bytes >= 4096 {
                            pause_flag.store(true, Ordering::Release);
                        }
                    },
                    control_pause,
                )
                .await
                .expect("pause returns Paused outcome");

            let paused_bytes = match paused {
                DownloadOutcome::Paused {
                    part_path,
                    downloaded_bytes,
                    total_bytes,
                } => {
                    assert_eq!(part_path, expected_part);
                    assert!(downloaded_bytes >= 4096);
                    assert_eq!(total_bytes, Some(full_len as u64));
                    downloaded_bytes
                }
                other => panic!("expected Paused outcome, got {other:?}"),
            };
            assert!(!dest.exists());
            assert!(expected_part.is_file());
            assert_eq!(
                std::fs::metadata(&expected_part).expect("part meta").len(),
                paused_bytes
            );
            assert!(pause_events.lock().expect("lock").last().is_some_and(|e| e.paused));

            // 2. Resume download with Range header (206 Partial Content).
            let resume_events = Arc::new(std::sync::Mutex::new(Vec::new()));
            let resume_events_cb = Arc::clone(&resume_events);
            let completed = cache
                .save_user_download_resumable(
                    &url,
                    &dest,
                    move |info| {
                        resume_events_cb.lock().expect("lock").push(info);
                    },
                    DownloadControl::default(),
                )
                .await
                .expect("resume succeeds");
            assert_eq!(completed, DownloadOutcome::Completed(dest.clone()));
            assert!(!expected_part.exists());
            assert_eq!(std::fs::read(&dest).expect("read final"), full_payload);
            {
                let recorded_resume = resume_events.lock().expect("lock");
                assert_eq!(
                    recorded_resume
                        .last()
                        .map(|i| (i.downloaded_bytes, i.total_bytes, i.paused)),
                    Some((full_len as u64, Some(full_len as u64), false))
                );
            }

            // 3. Cancel removes .part and returns Cancelled.
            let cancel_dest = downloads_dir.join("cancel.bin");
            let cancel_url = format!("http://{addr}/cancel.bin");
            let control_cancel = DownloadControl::default();
            let cancel_flag = Arc::clone(&control_cancel.cancel);
            let cancel_err = cache
                .save_user_download_resumable(
                    &cancel_url,
                    &cancel_dest,
                    move |info| {
                        if info.downloaded_bytes > 0 {
                            cancel_flag.store(true, Ordering::Release);
                        }
                    },
                    control_cancel,
                )
                .await
                .expect_err("cancel returns Cancelled");
            assert!(matches!(cancel_err, StoreError::Cancelled));
            assert!(!cancel_dest.exists());
            assert!(!part_path_for(&cancel_dest).exists());
        });

        server.join().expect("server thread");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn trim_memory_prunes_stale_entries_and_shrinks_capacity() {
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .expect("tokio runtime");

        let dir = temp_dir_for("trim_memory");
        let cache = MediaCache::new(&dir).expect("init media cache");

        let live_lock = Arc::new(Mutex::new(()));
        let cap_before = {
            let mut map = cache.in_flight.try_lock().expect("lock in_flight");
            for idx in 0..200 {
                let expired = Arc::new(Mutex::new(()));
                map.insert(format!("expired_{idx}"), Arc::downgrade(&expired));
            }
            map.insert("live".to_string(), Arc::downgrade(&live_lock));
            map.capacity()
        };
        assert!(cap_before >= 201);

        cache.trim_memory();
        {
            let map = cache.in_flight.try_lock().expect("lock after trim");
            assert_eq!(map.len(), 1);
            assert!(map.contains_key("live"));
            assert!(
                map.capacity() < cap_before,
                "expected capacity to shrink below {cap_before}, got {}",
                map.capacity()
            );
        }

        drop(live_lock);
        rt.block_on(async {
            cache.trim_memory();
        });
        let map = cache.in_flight.try_lock().expect("lock after final trim");
        assert!(map.is_empty());

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn download_verified_model_file_validates_sha256_caches_and_rejects_corrupt() {
        use tokio::io::AsyncReadExt;

        let dir = temp_dir_for("verified_model");
        let payload = b"GGML-VERIFIED-MODEL-PAYLOAD-1234567890".to_vec();
        let expected_len = payload.len() as u64;
        let expected_sha = format_sha256_hex(&Sha256::digest(&payload));

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .expect("bind loopback");
        let addr = listener.local_addr().expect("local addr");
        let hits = Arc::new(AtomicUsize::new(0));
        let hits_srv = Arc::clone(&hits);
        let payload_srv = payload.clone();

        let server = tokio::spawn(async move {
            for _ in 0..2 {
                let Ok((mut stream, _)) = listener.accept().await else {
                    break;
                };
                hits_srv.fetch_add(1, Ordering::SeqCst);
                let mut req_buf = Vec::with_capacity(1024);
                let mut tmp = [0u8; 512];
                while req_buf.len() < 4096 {
                    match stream.read(&mut tmp).await {
                        Ok(0) | Err(_) => break,
                        Ok(n) => {
                            req_buf.extend_from_slice(&tmp[..n]);
                            if req_buf.windows(4).any(|w| w == b"\r\n\r\n") {
                                break;
                            }
                        }
                    }
                }
                let req_text = String::from_utf8_lossy(&req_buf);
                let req_lower = req_text.to_ascii_lowercase();
                assert!(
                    !req_lower.contains("referer:"),
                    "model downloader must not send Referer header: {req_text}"
                );
                assert!(
                    req_lower.contains("user-agent: zalorust/1.0"),
                    "expected ZaloRust/1.0 user-agent: {req_text}"
                );
                let header = format!(
                    "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                    payload_srv.len()
                );
                let _ = stream.write_all(header.as_bytes()).await;
                let _ = stream.write_all(&payload_srv).await;
                let _ = stream.shutdown().await;
            }
        });

        let dest = dir.join("nested").join("model.bin");
        let url = format!("http://{addr}/model.bin");
        let events = Arc::new(std::sync::Mutex::new(Vec::<(u64, u64)>::new()));
        let events_cb = Arc::clone(&events);

        let downloaded_path = download_verified_model_file(
            &url,
            &dest,
            expected_len,
            &expected_sha,
            move |done, total| {
                events_cb.lock().expect("lock").push((done, total));
            },
        )
        .await
        .expect("valid model download succeeds");

        assert_eq!(downloaded_path, dest);
        assert_eq!(std::fs::read(&dest).expect("read model"), payload);
        assert!(verify_file_sha256(&dest, &expected_sha.to_ascii_uppercase()).expect("verify sha"));
        assert!(!verify_file_sha256(&dest, "   ").expect("blank sha returns false"));
        assert_eq!(hits.load(Ordering::SeqCst), 1);
        {
            let recorded = events.lock().expect("lock");
            assert!(!recorded.is_empty());
            assert_eq!(recorded.last().copied(), Some((expected_len, expected_len)));
            assert!(recorded.windows(2).all(|w| w[0].0 <= w[1].0));
        }

        let cached_events = Arc::new(std::sync::Mutex::new(Vec::<(u64, u64)>::new()));
        let cached_cb = Arc::clone(&cached_events);
        let cached_path = download_verified_model_file(
            &url,
            &dest,
            expected_len,
            &expected_sha,
            move |done, total| {
                cached_cb.lock().expect("lock").push((done, total));
            },
        )
        .await
        .expect("cached hit succeeds without HTTP request");
        assert_eq!(cached_path, dest);
        assert_eq!(hits.load(Ordering::SeqCst), 1);
        assert_eq!(
            *cached_events.lock().expect("lock"),
            vec![(expected_len, expected_len)]
        );

        let bad_dest = dir.join("corrupt").join("bad_model.bin");
        let bad_sha = "0".repeat(64);
        let err = download_verified_model_file(&url, &bad_dest, expected_len, &bad_sha, |_, _| {})
            .await
            .expect_err("wrong SHA-256 must fail");
        assert!(
            matches!(err, StoreError::Io(ref io_err) if io_err.kind() == ErrorKind::InvalidData),
            "expected InvalidData error, got: {err:?}"
        );
        assert_eq!(hits.load(Ordering::SeqCst), 2);
        assert!(!bad_dest.exists());

        let leftovers: Vec<_> = std::fs::read_dir(bad_dest.parent().expect("corrupt parent"))
            .expect("read corrupt parent")
            .filter_map(|e| e.ok())
            .collect();
        assert!(
            leftovers.is_empty(),
            "expected no leftover dest or .tmp files, found: {leftovers:?}"
        );

        server.await.expect("server task");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn empty_200_response_is_not_cached_and_zero_byte_cache_self_heals() {
        use tokio::io::AsyncReadExt;

        let dir = temp_dir_for("empty_200_and_zero_byte");
        let cache = MediaCache::new(&dir).expect("init media cache");

        // 1. Pre-existing 0-byte cache file is rejected by is_cached and cleaned by get_cached_bytes.
        let poisoned_url = "https://cdn.example/poisoned.jpg";
        let poisoned_path = cache.cached_path(poisoned_url);
        std::fs::write(&poisoned_path, b"").expect("seed 0-byte cache file");
        assert!(poisoned_path.exists());
        assert!(!cache.is_cached(poisoned_url));
        assert_eq!(cache.get_cached_bytes(poisoned_url).await, None);
        assert!(!poisoned_path.exists());

        // 2. Empty HTTP 200 responses must fail without writing to disk, and 0-byte files self-heal.
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .expect("bind loopback");
        let addr = listener.local_addr().expect("local addr");
        let real_payload = b"REAL-IMAGE-BYTES".to_vec();
        let real_payload_srv = real_payload.clone();

        let server = tokio::spawn(async move {
            for _ in 0..3 {
                let Ok((mut stream, _)) = listener.accept().await else {
                    break;
                };
                let mut req_buf = Vec::with_capacity(1024);
                let mut tmp = [0u8; 512];
                while req_buf.len() < 4096 {
                    match stream.read(&mut tmp).await {
                        Ok(0) | Err(_) => break,
                        Ok(n) => {
                            req_buf.extend_from_slice(&tmp[..n]);
                            if req_buf.windows(4).any(|w| w == b"\r\n\r\n") {
                                break;
                            }
                        }
                    }
                }
                let req_text = String::from_utf8_lossy(&req_buf);
                let first_line = req_text.lines().next().unwrap_or("");
                if first_line.contains("/healed.jpg") {
                    let header = format!(
                        "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                        real_payload_srv.len()
                    );
                    let _ = stream.write_all(header.as_bytes()).await;
                    let _ = stream.write_all(&real_payload_srv).await;
                } else {
                    let _ = stream
                        .write_all(
                            b"HTTP/1.1 200 OK\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
                        )
                        .await;
                }
                let _ = stream.shutdown().await;
            }
        });

        let empty_fetch_url = format!("http://{addr}/empty_fetch.jpg");
        let err_fetch = cache
            .fetch_or_cached(&empty_fetch_url, None)
            .await
            .expect_err("empty 200 response must error in fetch_or_cached");
        assert!(matches!(err_fetch, StoreError::HttpStatus { status: 204, .. }));
        assert!(!cache.cached_path(&empty_fetch_url).exists());
        assert!(!cache.is_cached(&empty_fetch_url));

        let empty_stream_url = format!("http://{addr}/empty_stream.jpg");
        let err_stream = cache
            .fetch_to_path_or_cached(&empty_stream_url)
            .await
            .expect_err("empty 200 response must error in fetch_to_path_or_cached");
        assert!(matches!(err_stream, StoreError::HttpStatus { status: 204, .. }));
        assert!(!cache.cached_path(&empty_stream_url).exists());
        assert!(!cache.is_cached(&empty_stream_url));

        let healed_url = format!("http://{addr}/healed.jpg");
        let healed_path = cache.cached_path(&healed_url);
        std::fs::write(&healed_path, b"").expect("seed 0-byte file before fetch_to_path_or_cached");
        assert!(!cache.is_cached(&healed_url));
        let fetched_path = cache
            .fetch_to_path_or_cached(&healed_url)
            .await
            .expect("0-byte cache file should self-heal via re-fetch");
        assert_eq!(fetched_path, healed_path);
        assert_eq!(
            std::fs::read(&fetched_path).expect("read healed file"),
            real_payload
        );
        assert!(cache.is_cached(&healed_url));

        server.await.expect("server task");

        // 3. put_bytes + invalidate removes cached entry and handles missing/empty/invalid URLs safely.
        let inv_url = "https://cdn.example/invalidate_target.jpg";
        let inv_path = cache
            .put_bytes(inv_url, b"VALID-CACHED-DATA")
            .expect("put bytes");
        assert!(inv_path.exists());
        assert!(cache.is_cached(inv_url));

        cache.invalidate(inv_url).await;
        assert!(!inv_path.exists());
        assert!(!cache.is_cached(inv_url));
        assert_eq!(cache.get_cached_bytes(inv_url).await, None);

        cache.invalidate(inv_url).await;
        cache.invalidate("").await;
        cache.invalidate("not-a-valid-url").await;

        let _ = std::fs::remove_dir_all(&dir);
    }
}
