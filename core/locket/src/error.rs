use std::path::PathBuf;

use schema::Transient;
use schema::nix::Exited;
use wasip3::filesystem::types::ErrorCode;

use crate::config;

/// The error of an operation of this crate. A component's export returns it as a [`schema::Error`]:
/// `retry` where it is [transient](Transient), and `reject` otherwise.
#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error(transparent)]
    Request(#[from] schema::Error),
    #[error("no setting `{0}`")]
    Unset(String),
    #[error("invalid setting `{name}`")]
    Setting {
        name: String,
        #[source]
        source: Box<dyn std::error::Error + Send + Sync>,
    },
    #[error("failed to read the settings")]
    Config(#[source] config::store::Error),
    #[error("the component has no directory that contains `{}`", .0.display())]
    Outside(PathBuf),
    #[error("failed to {operation} `{}`", path.display())]
    Filesystem {
        operation: &'static str,
        path: PathBuf,
        #[source]
        code: ErrorCode,
    },
    #[error(transparent)]
    Exited(#[from] Exited),
    #[error("the body's writer was dropped unfinished")]
    Unfinished,
    #[error("the body's reader stopped reading")]
    Unread,
}

impl Transient for Error {
    fn is_transient(&self) -> bool {
        match self {
            Error::Request(error) => error.is_transient(),
            Error::Filesystem { code, .. } => transient(code),
            Error::Config(_) | Error::Unread => true,
            Error::Unset(_)
            | Error::Setting { .. }
            | Error::Outside(_)
            | Error::Exited(_)
            | Error::Unfinished => false,
        }
    }
}

fn transient(code: &ErrorCode) -> bool {
    matches!(
        code,
        ErrorCode::Busy
            | ErrorCode::Deadlock
            | ErrorCode::InProgress
            | ErrorCode::Interrupted
            | ErrorCode::Io
            | ErrorCode::InsufficientMemory
            | ErrorCode::InsufficientSpace
            | ErrorCode::Quota
            | ErrorCode::TextFileBusy
    )
}

pub type Result<T, E = Error> = std::result::Result<T, E>;
