//! [`Error`], what keeps a simulation from running.

use std::io;

use schema::Name;

/// The result of an operation of the simulation.
pub type Result<T, E = Error> = std::result::Result<T, E>;

/// What keeps a simulation from running.
#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("failed to write the files of the simulation")]
    Files(#[from] io::Error),
    #[error("failed to read the release's component `{component}`")]
    Release {
        component: Name,
        #[source]
        source: Box<dyn std::error::Error + Send + Sync>,
    },
    #[error("invalid credential on the disk of `{host}`")]
    Credential {
        host: Name,
        #[source]
        source: identity::Error,
    },
    #[error("failed to bind an endpoint of the simulation")]
    Endpoint(#[source] net::Error),
    #[error("failed to start the kernel of `{host}`")]
    Kernel {
        host: Name,
        #[source]
        source: kernel::Error,
    },
    #[error("`{0}` is running")]
    Running(Name),
    #[error("a stand-in of the simulation failed")]
    Task(#[source] tokio::task::JoinError),
}
