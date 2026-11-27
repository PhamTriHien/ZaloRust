//! Error definitions for local storage, session encryption, SQLite, and media caching.

use thiserror::Error;

/// Unified error type returned by `zalo-store` operations.
#[derive(Debug, Error)]
pub enum StoreError {
    /// Filesystem I/O failure.
    #[error("I/O error: {0}")]
    Io(#[from] std::io::Error),

    /// SQLite database failure.
    #[error("SQLite error: {0}")]
    Sqlite(#[from] rusqlite::Error),

    /// JSON serialization or deserialization failure.
    #[error("JSON serialization error: {0}")]
    Json(#[from] serde_json::Error),

    /// HTTP client transport failure.
    #[error("HTTP request error: {0}")]
    Http(#[from] reqwest::Error),

    /// Non-success HTTP status returned when downloading media.
    #[error("HTTP status {status} while fetching {url}")]
    HttpStatus { url: String, status: u16 },

    /// Invalid or unsupported URL passed to cache operations.
    #[error("Invalid URL: {0}")]
    InvalidUrl(String),

    /// Invalid argument or constraint violation supplied by caller.
    #[error("Invalid input: {0}")]
    InvalidInput(String),

    /// Windows DPAPI encryption or decryption failure.
    #[error("Cryptographic operation failed: {0}")]
    Crypto(String),

    /// Failure resolving the application data directory.
    #[error("Failed to resolve storage directory: {0}")]
    PathResolution(String),

    /// Internal mutex poisoning on the shared SQLite connection.
    #[error("Database lock poisoned: {0}")]
    LockPoisoned(String),

    /// Operation cancelled by caller.
    #[error("Operation cancelled")]
    Cancelled,
}

/// Convenience `Result` alias using [`StoreError`].
pub type Result<T> = std::result::Result<T, StoreError>;
