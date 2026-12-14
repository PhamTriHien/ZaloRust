//! Local persistence, DPAPI encrypted session storage, SQLite WAL database, and media cache for ZaloRust.

pub mod db;
pub mod error;
pub mod media_cache;
pub mod paths;
pub mod session;

pub use db::{
    BackupImportStats, DbBoardItem, DbConversation, DbE2eeIdentity, DbE2eeKeyRecord,
    DbE2eeMetadata, DbGroup, DbGroupMember, DbMediaStoreItem, DbMessage, DbQuickMessage, DbQuote,
    DbReaction, DbScheduledMessage, DbStickerCache, DbTodoComment, DbUser, DbZCloudItem,
    MessageSearchFilter, StoredE2eeGroupMetadata, StoredE2eeSenderKey, ZaloDb, delivery_state,
    fold_vietnamese, is_encrypted_backup_bytes, thread_type,
};
pub use error::{Result, StoreError};
pub use media_cache::{
    CacheCategory, CacheCategoryStats, DownloadControl, DownloadOutcome, DownloadProgressInfo,
    MediaCache, build_media_client, build_streaming_media_client, download_verified_model_file,
    url_cache_key, verify_file_sha256,
};
pub use paths::{
    account_custom_stickers_dir, account_media_cache_dir, models_dir,
    peek_account_media_cache_dir, peek_media_cache_dir, peek_models_dir, peek_voip_dir, voip_dir,
};
pub use session::{
    AccountIndex, AccountProfileSummary, AccountStore, ActiveAccountPaths, AppLockConfig,
    AppLockVault, PCloudKeyRecord, PCloudKeyVault, SessionCredentials, SessionVault,
    StoredCookieRecord, hash_app_lock_passcode, verify_app_lock_passcode,
};
