use thiserror::Error;

/// Unified error type for `zalo-proto`.
#[derive(Debug, Error)]
pub enum ZaloError {
    /// HTTP transport or request failure.
    #[error("{}", format_http_error(.0))]
    Http(#[from] reqwest::Error),

    /// WebSocket transport, handshake, or framing failure.
    #[error("WebSocket error: {0}")]
    WebSocket(String),

    /// JSON serialization or deserialization failure.
    #[error("JSON error: {0}")]
    Json(#[from] serde_json::Error),

    /// Filesystem or stream I/O failure.
    #[error("I/O error: {0}")]
    Io(#[from] std::io::Error),

    /// Invalid URL or URI.
    #[error("URL error: {0}")]
    Url(#[from] url::ParseError),

    /// Cryptographic encryption, decryption, or key length error.
    #[error("Crypto error: {0}")]
    Crypto(String),

    /// Zlib decompression failure.
    #[error("Decompression error: {0}")]
    Compression(String),

    /// Cookie parsing or lookup failure.
    #[error("Cookie error: {0}")]
    Cookie(String),

    /// Error returned by Zalo API (`error_code != 0`).
    #[error("Zalo API error ({code:?}): {message}")]
    Api {
        /// Numeric Zalo `error_code`, when provided.
        code: Option<i64>,
        /// Server-provided error message.
        message: String,
    },

    /// QR login was cancelled by caller.
    #[error("QR login aborted")]
    LoginQrAborted,

    /// QR login was declined on the mobile device.
    #[error("QR login declined (code: {code})")]
    LoginQrDeclined {
        /// QR session token/code that was declined.
        code: String,
    },

    /// QR login timed out before scan/confirm completed.
    #[error("QR login expired")]
    LoginQrExpired,

    /// Required login credentials field was missing or empty.
    #[error("Missing credentials: {0}")]
    MissingCredentials(&'static str),

    /// Invalid argument passed to an API method.
    #[error("Invalid argument: {0}")]
    InvalidArgument(String),

    /// Session is not authenticated or was logged out.
    #[error("Not logged in")]
    NotLoggedIn,

    /// WebSocket was closed due to another client opening a session.
    #[error("Duplicate WebSocket connection (code 3000)")]
    DuplicateConnection,

    /// Asynchronous wait (e.g. file upload completion over WS) timed out.
    #[error("Timeout: {0}")]
    Timeout(String),

    /// Operation was explicitly cancelled by the caller.
    #[error("Cancelled")]
    Cancelled,
}

impl ZaloError {
    /// Constructs a [`ZaloError::Api`] value.
    pub fn api(code: Option<i64>, message: impl Into<String>) -> Self {
        Self::Api {
            code,
            message: message.into(),
        }
    }

    /// Returns the Zalo `error_code` if this error came from a server API response.
    pub fn api_code(&self) -> Option<i64> {
        match self {
            Self::Api { code, .. } => *code,
            _ => None,
        }
    }
}

/// Crate-wide `Result` alias using [`ZaloError`].
pub type Result<T> = std::result::Result<T, ZaloError>;

fn format_http_error(err: &reqwest::Error) -> String {
    format_error_chain("HTTP error", err)
}

fn format_error_chain(prefix: &str, err: &dyn std::error::Error) -> String {
    use std::fmt::Write as _;

    let mut out = format!("{prefix}: {err}");
    let mut source = err.source();
    while let Some(cause) = source {
        let _ = write!(out, ": {cause}");
        source = cause.source();
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fmt;

    #[derive(Debug)]
    struct ChainErr {
        msg: &'static str,
        src: Option<Box<ChainErr>>,
    }

    impl fmt::Display for ChainErr {
        fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
            f.write_str(self.msg)
        }
    }

    impl std::error::Error for ChainErr {
        fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
            self.src
                .as_deref()
                .map(|s| s as &(dyn std::error::Error + 'static))
        }
    }

    #[test]
    fn format_error_chain_includes_nested_sources() {
        let root = ChainErr {
            msg: "tcp reset by peer",
            src: None,
        };
        let mid = ChainErr {
            msg: "tls handshake failed",
            src: Some(Box::new(root)),
        };
        let top = ChainErr {
            msg: "error sending request for url",
            src: Some(Box::new(mid)),
        };
        assert_eq!(
            format_error_chain("HTTP error", &top),
            "HTTP error: error sending request for url: tls handshake failed: tcp reset by peer"
        );
    }

    #[tokio::test]
    async fn zalo_error_http_display_includes_source_chain() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        drop(listener);
        let err = reqwest::Client::new()
            .get(format!("http://{addr}/fail"))
            .send()
            .await
            .unwrap_err();
        let zerr = ZaloError::from(err);
        let msg = zerr.to_string();
        assert!(msg.starts_with("HTTP error: "));
        assert!(msg.matches(": ").count() >= 2, "unexpected msg: {msg}");
    }
}
