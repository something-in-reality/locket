//! [`Error`], what keeps a simulation from running.

use std::io;

use schema::Name;

/// The result of an operation of the simulation.
pub type Result<T, E = Error> = std::result::Result<T, E>;

/// What keeps a simulation from running. A failure of the locket that it runs is no error: a
/// program that fails exits unsuccessfully, a vendor answers a request with its own error, and
/// the locket records both.
#[derive(Debug, thiserror::Error)]
pub enum Error {
    /// A file of the simulation's directory is not read or written.
    #[error("failed to write the files of the simulation")]
    Files(#[from] io::Error),
    /// The `component.toml` of a component of the release is not TOML.
    #[error("failed to read the release's component `{component}`")]
    Release {
        /// The component.
        component: Name,
        /// Why it is not read.
        #[source]
        source: Box<dyn std::error::Error + Send + Sync>,
    },
    /// The credential on a host's disk is not a host's.
    #[error("invalid credential on the disk of `{host}`")]
    Credential {
        /// The host.
        host: Name,
        /// Why the credential is invalid.
        #[source]
        source: identity::Error,
    },
    /// A kernel's endpoint does not bind.
    #[error("failed to bind an endpoint of the simulation")]
    Endpoint(#[source] net::Error),
    /// A host's kernel does not start.
    #[error("failed to start the kernel of `{host}`")]
    Kernel {
        /// The host.
        host: Name,
        /// Why it does not start.
        #[source]
        source: kernel::Error,
    },
    /// A host is started that runs already.
    #[error("`{0}` is running")]
    Running(Name),
    /// A stand-in panicked.
    #[error("a stand-in of the simulation failed")]
    Task(#[source] tokio::task::JoinError),
}
