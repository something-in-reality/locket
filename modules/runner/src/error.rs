//! The crate's [`Error`].

use std::io;
use std::path::PathBuf;

use client::identity::Name;

use crate::config::Outgoing;

/// The error of a library whose type this crate does not name.
pub(crate) type Source = Box<dyn std::error::Error + Send + Sync>;

/// The result of a `runner` operation.
pub type Result<T, E = Error> = std::result::Result<T, E>;

/// What reading a configuration, loading an app or joining the locket fails at.
#[derive(Debug, thiserror::Error)]
pub enum Error {
    /// The configuration's file cannot be read.
    #[error("failed to read `{}`", path.display())]
    Read {
        /// The file.
        path: PathBuf,
        /// The I/O error.
        source: io::Error,
    },
    /// The text is no configuration.
    #[error("invalid runner configuration")]
    Parse(#[source] toml::de::Error),
    /// A watched bucket is no bucket the app opens: no name, or another prefix's topic its `read`
    /// does not hold.
    #[error("app `{app}` watches `{bucket}`, which it does not read")]
    Bucket {
        /// The app.
        app: Name,
        /// The bucket's identifier.
        bucket: String,
    },
    /// A secret is named as one of the app's settings.
    #[error("secret `{name}` of app `{app}` is named as a setting")]
    Secret {
        /// The app.
        app: Name,
        /// The secret's name.
        name: String,
    },
    /// Two apps answer one host name.
    #[error("host name `{name}` answered by two apps")]
    Ingress {
        /// The host name.
        name: String,
    },
    /// The engine cannot be created: its configuration, its linker or its epoch's thread.
    #[error("failed to create the engine")]
    Engine(#[source] Source),
    /// The file is no component the engine compiles.
    #[error("failed to compile `{}` of app `{app}`", path.display())]
    Compile {
        /// The app.
        app: Name,
        /// The component's file.
        path: PathBuf,
        /// What wasmtime refused.
        source: Source,
    },
    /// The component imports an interface the runner does not implement.
    #[error("app `{app}` imports `{import}`, which the runner does not implement")]
    Unimplemented {
        /// The app.
        app: Name,
        /// The import, as the component names it.
        import: String,
    },
    /// The component imports an interface its options do not grant.
    #[error("app `{app}` imports `{import}`, which needs outgoing `{grant:?}`")]
    Ungranted {
        /// The app.
        app: Name,
        /// The import, as the component names it.
        import: String,
        /// The grant it needs.
        grant: Outgoing,
    },
    /// The component's imports do not link: a version or a type the runner's differs from.
    #[error("failed to link app `{app}`")]
    Link {
        /// The app.
        app: Name,
        /// What wasmtime refused.
        source: Source,
    },
    /// The component lacks an export its options need: `wasi:http/handler` for an ingress,
    /// `wasi:keyvalue/watcher` for a watched bucket.
    #[error("app `{app}` exports no `{export}`")]
    Unexported {
        /// The app.
        app: Name,
        /// The export.
        export: &'static str,
    },
    /// A secret the app reads cannot be read from the runner's credentials.
    #[error("failed to read secret `{name}` of app `{app}`")]
    Credential {
        /// The app.
        app: Name,
        /// The secret's name.
        name: String,
        /// The I/O error.
        source: io::Error,
    },
    /// The runner's client cannot join the locket.
    #[error("failed to connect runner")]
    Connect(#[source] client::Error),
}

impl Error {
    /// Returns whether trying again unchanged may succeed: the locket did not answer the
    /// client.
    #[must_use]
    pub fn is_transient(&self) -> bool {
        match self {
            Error::Connect(source) => source.is_transient(),
            Error::Read { .. }
            | Error::Parse(_)
            | Error::Bucket { .. }
            | Error::Secret { .. }
            | Error::Ingress { .. }
            | Error::Engine(_)
            | Error::Compile { .. }
            | Error::Unimplemented { .. }
            | Error::Ungranted { .. }
            | Error::Link { .. }
            | Error::Unexported { .. }
            | Error::Credential { .. } => false,
        }
    }
}
