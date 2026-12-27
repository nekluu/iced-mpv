use std::fmt;
use std::path::PathBuf;

/// Errors returned by [`crate::Video`] initialization and playback controls.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Error {
    /// An error code returned by `libmpv`.
    Mpv {
        action: &'static str,
        code: i32,
        message: String,
    },
    /// A string argument contained an interior NUL byte.
    InvalidInput(&'static str),
    /// A filesystem path could not be converted into a valid `libmpv` URI/path.
    InvalidPath(PathBuf),
    /// Initialization of threads or rendering resources failed.
    Init(String),
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Mpv {
                action,
                code,
                message,
            } => write!(f, "mpv {action} failed: {message} ({code})"),
            Self::InvalidInput(what) => {
                write!(f, "invalid {what}: contains interior NUL byte")
            }
            Self::InvalidPath(path) => {
                write!(f, "invalid path: {}", path.display())
            }
            Self::Init(msg) => write!(f, "initialization error: {msg}"),
        }
    }
}

impl std::error::Error for Error {}
