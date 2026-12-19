//! Error type shared by every module of the agent layer.

use std::fmt;

/// Result alias used throughout `hermit-agent`.
pub type Result<T> = std::result::Result<T, Error>;

/// Everything that can go wrong while driving a browser over CDP.
#[derive(Debug, Clone, PartialEq)]
pub enum Error {
    /// A socket or file operation failed.
    Io(String),
    /// The endpoint could not be resolved to a browser websocket URL.
    Endpoint(String),
    /// The websocket to the browser failed or was closed.
    Closed(String),
    /// The browser answered a command with a protocol error.
    Protocol {
        /// CDP error code.
        code: i64,
        /// CDP error message.
        message: String,
    },
    /// A wait, command or script ran out of time.
    Timeout(String),
    /// A ref such as `e12` is malformed or was never issued.
    BadRef(String),
    /// A ref pointed at a node that is gone and could not be recovered.
    StaleRef(String),
    /// A lookup (tab, element, output id) found nothing.
    NotFound(String),
    /// A caller-supplied argument was invalid.
    InvalidArgument(String),
    /// The in-page operation reported a failure.
    Page(String),
    /// The sandbox failed to run a script.
    Script(String),
}

impl fmt::Display for Error {
    /// Writes a one-line human readable description of the error.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Error::Io(m) => write!(f, "io error: {m}"),
            Error::Endpoint(m) => write!(f, "endpoint error: {m}"),
            Error::Closed(m) => write!(f, "connection closed: {m}"),
            Error::Protocol { code, message } => write!(f, "cdp error {code}: {message}"),
            Error::Timeout(m) => write!(f, "timeout: {m}"),
            Error::BadRef(m) => write!(f, "bad ref: {m}"),
            Error::StaleRef(m) => write!(f, "stale ref: {m}"),
            Error::NotFound(m) => write!(f, "not found: {m}"),
            Error::InvalidArgument(m) => write!(f, "invalid argument: {m}"),
            Error::Page(m) => write!(f, "page error: {m}"),
            Error::Script(m) => write!(f, "script error: {m}"),
        }
    }
}

impl std::error::Error for Error {}

impl From<std::io::Error> for Error {
    /// Wraps an I/O error.
    fn from(e: std::io::Error) -> Self {
        Error::Io(e.to_string())
    }
}

impl From<serde_json::Error> for Error {
    /// Wraps a JSON error as an invalid argument.
    fn from(e: serde_json::Error) -> Self {
        Error::InvalidArgument(e.to_string())
    }
}

impl From<tokio_tungstenite::tungstenite::Error> for Error {
    /// Wraps a websocket error as a closed connection.
    fn from(e: tokio_tungstenite::tungstenite::Error) -> Self {
        Error::Closed(e.to_string())
    }
}
