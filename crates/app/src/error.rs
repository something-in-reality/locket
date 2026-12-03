//! What loading and running an app refuses.

use std::path::PathBuf;
use std::time::Duration;

use http::StatusCode;
use identity::Name;

/// An error from a source this crate does not name.
pub(crate) type Source = Box<dyn std::error::Error + Send + Sync>;

/// The result of an operation of this crate.
pub type Result<T, E = Error> = std::result::Result<T, E>;

/// What loading and running an app refuses.
#[derive(Debug, thiserror::Error)]
pub enum Error {
    /// The engine could not be created: its configuration, its pool's reservation or its thread.
    #[error("failed to create the engine")]
    Engine {
        /// What wasmtime or the system refused.
        #[source]
        source: Source,
    },
    /// The file is not a component the engine compiles.
    #[error("failed to compile `{}`", path.display())]
    Compile {
        /// The component's path.
        path: PathBuf,
        /// What wasmtime refused.
        #[source]
        source: Source,
    },
    /// The component imports what no host provides, or exports neither `wasi:http/handler` nor
    /// `locket:app/handler`.
    #[error("app `{app}` is no app a host runs")]
    Link {
        /// The app.
        app: Name,
        /// What wasmtime refused.
        #[source]
        source: Source,
    },
    /// No instance could be created: the pool is full, or memory ran out.
    #[error("failed to instantiate app `{app}`")]
    Instantiate {
        /// The app.
        app: Name,
        /// What wasmtime refused.
        #[source]
        source: Source,
    },
    /// The request cannot be handed to an app; `status` answers it.
    #[error("refused a request with status {status}")]
    Refused {
        /// The status the caller answers with.
        status: StatusCode,
    },
    /// The app exports no `export`, which the call needs.
    #[error("app `{app}` exports no `{export}`")]
    Unexported {
        /// The app.
        app: Name,
        /// The export.
        export: &'static str,
    },
    /// The app sent no response headers within [`RESPONSE`](crate::RESPONSE), or handled no record within
    /// [`HANDLE`](crate::HANDLE): `bound`.
    #[error("app `{app}` answered nothing within {bound:?}")]
    Expired {
        /// The app.
        app: Name,
        /// The time it had.
        bound: Duration,
    },
    /// The app trapped, answered with an error code instead of a response, or answered a record
    /// with outputs the host refuses.
    #[error("app `{app}` failed to answer")]
    Failed {
        /// The app.
        app: Name,
        /// The trap or the error code.
        #[source]
        source: Source,
    },
    /// A response's body failed, stalled for [`IDLE`](crate::IDLE), or its app trapped.
    #[error("failed to read a response's body")]
    Body {
        /// Why the body ended.
        #[source]
        source: wasmtime_wasi_http::Error,
    },
}

impl Error {
    /// Returns whether the same request may succeed later: when the pool frees an instance, or a
    /// slow app answers in time.
    pub fn is_transient(&self) -> bool {
        match self {
            Error::Instantiate { .. } | Error::Expired { .. } => true,
            Error::Engine { .. }
            | Error::Compile { .. }
            | Error::Link { .. }
            | Error::Unexported { .. }
            | Error::Refused { .. }
            | Error::Failed { .. }
            | Error::Body { .. } => false,
        }
    }
}
