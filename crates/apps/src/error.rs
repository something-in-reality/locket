//! The crate's error: the components' directory unreadable, an entry other than a component, the
//! log past a request's deadline, and the listener failing.

use std::path::PathBuf;

/// The result of an `apps` operation.
pub type Result<T, E = Error> = std::result::Result<T, E>;

/// What `apps` refuses.
#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum Error {
    /// The directory of components is unreadable.
    #[error("reading the components in {}", path.display())]
    Components {
        /// The directory.
        path: PathBuf,
        /// What reading it refused.
        source: std::io::Error,
    },
    /// An entry of the directory is other than `<app>.wasm`, an app's name.
    #[error("expected a component named `<app>.wasm`, found {}", path.display())]
    Name {
        /// The entry.
        path: PathBuf,
    },
    /// The linker refused an interface of an app's world.
    #[error("linking an app's world")]
    Linker(#[source] Box<dyn std::error::Error + Send + Sync>),
    /// A call to the log outlasted its request's deadline.
    #[error("the log did not answer before the request's deadline")]
    LogDeadline,
    /// The listener failed to accept a connection.
    #[error("accepting an HTTP connection")]
    Accept(#[source] std::io::Error),
}
