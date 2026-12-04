//! The crate's [`Error`].

use std::time::Duration;

use client::log::Offset;

/// The result of a builder's operation.
pub type Result<T, E = Error> = std::result::Result<T, E>;

/// What running the builder's jobs fails at; a job's own failure is its run's.
#[derive(Debug, thiserror::Error)]
pub enum Error {
    /// The log refused or did not answer a fold of the `job` or `run` topic.
    #[error("failed to fold the jobs")]
    Fold(#[source] client::log::Error),
    /// A fold of the log ended.
    #[error("fold of the log ended")]
    Ended,
    /// The log refused or did not answer a run of a job.
    #[error("failed to append the run of job `{job}`")]
    Append {
        /// The offset of the job.
        job: Offset,
        /// What the log refused.
        source: client::log::Error,
    },
    /// The nix daemon refused or failed.
    #[error("nix daemon failed")]
    Nix(#[source] nix::Error),
    /// The nix daemon did not answer within the bound.
    #[error("nix daemon timed out after {0:?}")]
    Timeout(Duration),
    /// A closure failed to install or add, for a reason that may pass.
    #[error("failed to move a closure")]
    Install(#[source] closure::Error),
    /// The blob store failed.
    #[error("blob store failed")]
    Store(#[source] client::blob::Error),
    /// The job's files failed to write.
    #[error("failed to write the job's files")]
    Files(#[source] std::io::Error),
}

impl Error {
    /// Returns whether running the jobs may succeed if tried again as it is.
    #[must_use]
    pub fn is_transient(&self) -> bool {
        match self {
            Error::Fold(source) | Error::Append { source, .. } => source.is_transient(),
            Error::Nix(source) => source.is_transient(),
            Error::Install(source) => source.is_transient(),
            Error::Store(source) => source.is_transient(),
            Error::Ended | Error::Timeout(_) => true,
            Error::Files(_) => false,
        }
    }
}
