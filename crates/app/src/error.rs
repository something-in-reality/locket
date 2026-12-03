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
    /// The component's topics are refused, it imports what no host provides, or it exports
    /// neither `wasi:http/handler` nor a topic.
    #[error("unknown app `{app}`")]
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
    /// The app exports no `export`, which the call needs: `wasi:http/handler`, or the topic of a
    /// record.
    #[error("app `{app}` exports no `{export}`")]
    Unexported {
        /// The app.
        app: Name,
        /// The export.
        export: String,
    },
    /// A record's value is no value of the type the app's `handle` of its topic takes.
    #[error("a record of `{topic}` is no value of the type app `{app}` takes")]
    Invalid {
        /// The app.
        app: Name,
        /// The record's topic.
        topic: String,
        /// Why the value's WAVE text does not parse as the type.
        #[source]
        source: wasmtime::component::wasm_wave::parser::ParserError,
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
    /// The app trapped, answered with an error code instead of a response, or appended a record
    /// the host refuses.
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
            | Error::Invalid { .. }
            | Error::Refused { .. }
            | Error::Failed { .. }
            | Error::Body { .. } => false,
        }
    }
}
