//! [`Error`], the failures of the operations of this crate, each classified as transient once.

use std::path::PathBuf;

use schema::Transient;
use schema::nix::Exited;
use wasip3::filesystem::types::ErrorCode;

use crate::config;

/// The reason an operation of this crate failed.
///
/// A component's export returns it as the WIT's [`schema::Error`], through schema's conversion of
/// a [`Transient`] error: [`schema::Error::Retry`] where [`is_transient`](Transient::is_transient)
/// returns `true`, and [`schema::Error::Reject`] otherwise.
#[derive(Debug, thiserror::Error)]
pub enum Error {
    /// A request to the kernel or to another component failed, as its handler classified it.
    #[error(transparent)]
    Request(#[from] schema::Error),
    /// The component has no setting of this name.
    #[error("no setting `{0}`")]
    Unset(String),
    /// A setting does not parse as the value it configures.
    #[error("invalid setting `{name}`")]
    Setting {
        /// The setting's name.
        name: String,
        /// Why its value does not parse.
        #[source]
        source: Box<dyn std::error::Error + Send + Sync>,
    },
    /// `wasi:config` failed to read the component's settings.
    #[error("failed to read the settings")]
    Config(#[source] config::store::Error),
    /// No directory preopened for the component contains the path: it is not connected for it.
    #[error("not connected for `{}`", .0.display())]
    Unconnected(PathBuf),
    /// A `wasi:filesystem` operation on a path failed.
    #[error("failed to {operation} `{}`", path.display())]
    Filesystem {
        /// The operation, a verb such as `open` or `write`.
        operation: &'static str,
        /// The path it was performed on.
        path: PathBuf,
        /// The failure `wasi:filesystem` returned.
        #[source]
        code: ErrorCode,
    },
    /// A program exited with a status other than 0.
    #[error(transparent)]
    Exited(#[from] Exited),
    /// A body's writer was dropped before it finished, so its bytes are incomplete.
    #[error("the body's writer was dropped unfinished")]
    Unfinished,
    /// A body's reader stopped reading before its writer finished.
    #[error("the body's reader stopped reading")]
    Unread,
}

impl Transient for Error {
    /// Returns whether the operation may succeed if repeated unchanged: a request its handler
    /// answered `retry`, a failure of `wasi:config`, a filesystem operation that failed because the
    /// device was busy, full or failing or the call was interrupted, or a body whose reader stopped
    /// reading. A setting that is missing or invalid, a path the component is not connected for, a
    /// program that exited unsuccessfully and a body whose writer was dropped fail again.
    fn is_transient(&self) -> bool {
        match self {
            Error::Request(error) => error.is_transient(),
            Error::Filesystem { code, .. } => transient(code),
            Error::Config(_) | Error::Unread => true,
            Error::Unset(_)
            | Error::Setting { .. }
            | Error::Unconnected(_)
            | Error::Exited(_)
            | Error::Unfinished => false,
        }
    }
}

/// Returns whether a filesystem operation that failed with `code` may succeed if repeated: the
/// device was busy, full or failing, or the call was interrupted. A missing file, a denied access
/// and an invalid path fail again.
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

/// The result of an operation of this crate.
pub type Result<T, E = Error> = std::result::Result<T, E>;
