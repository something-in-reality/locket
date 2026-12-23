//! What can be wrong in the files, and what to do about it.

use std::fmt;
use std::path::PathBuf;

use schema::proxy::Conflict;
use schema::{Hostname, Interface, Name, ParseError, TopicName};

use crate::SecretFile;

/// What is wrong in the files.
#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("failed to read `{}`", .path.display())]
    Unread {
        path: PathBuf,
        #[source]
        source: Box<dyn std::error::Error + Send + Sync>,
    },
    #[error("invalid TOML in `{file}` at line {line}: {message}")]
    Syntax {
        file: String,
        line: usize,
        message: String,
    },
    #[error("invalid `{key}` in `{file}`: {message}")]
    Value {
        file: String,
        key: String,
        message: String,
    },
    #[error(transparent)]
    Parse(#[from] ParseError),
    #[error("`{0}` lists `root` as a user")]
    Root(Name),
    #[error("{0}, which takes the locket's key")]
    Keyless(String),
    #[error("the locket has no `database`")]
    NoDatabase,
    #[error("the locket has no `builder`")]
    NoBuilder,
    #[error("the locket has a `database`, and no `storage`")]
    NoStorage,
    #[error("app `{app}` is on {hosts} hosts, and an app runs on one")]
    Several { app: Name, hosts: usize },
    #[error("failed to find the one component that serves the builds of `{host}`")]
    Unserved {
        host: Name,
        #[source]
        source: Box<schema::declaration::Unexported>,
    },
    #[error("app name `{0}` is reserved for locket")]
    Reserved(Name),
    #[error("unexpected key `runs` in `component.toml` of app `{0}`")]
    Runs(Name),
    #[error(transparent)]
    Served(#[from] Conflict),
    #[error("hostname `{0}` is served at the proxy, but the locket has no `proxy`")]
    Unproxied(Hostname),
    #[error("relay `{0}` is served by the proxy, and the locket has no proxy that runs NixOS")]
    Unrelayed(Hostname),
    #[error("hostname `{0}` is served by the proxy and cannot have its own address records")]
    Addressed(Hostname),
    #[error("topic `{0}` is defined more than once")]
    DefinedTwice(TopicName),
    #[error("`{component}` defines `{topic}`, and every topic of `locket` is locket's own")]
    Reserving { component: Name, topic: TopicName },
    #[error("`{component}` imports `{interface}`, which no one component exports")]
    Unanswered {
        component: Name,
        interface: Interface,
    },
    #[error("`{0}` imports `wasi:http/handler`, which no component may import")]
    Handler(Name),
    #[error("`{component}` sets `{setting}`, which is reserved for locket")]
    Settled { component: Name, setting: String },
    #[error("sealed file `{0}` not found")]
    Unsealed(SecretFile),
    #[error("the locket has no folder of the accounts of `{0}`")]
    Folderless(Name),
    #[error("`{0}` writes to a bucket, but the locket has no `relay` to issue its tokens")]
    Unissued(Name),
    #[error("`{host}` needs an account for `{vendor}`, which provides {need}")]
    Unprovided {
        host: Name,
        vendor: Name,
        need: Need,
    },
    #[error("no image is published for the platform of `{0}`, so nothing makes its `machine`")]
    Imageless(Name),
    #[error("unknown account `{vendor} {account}` for `{host}`")]
    Unaccounted {
        host: Name,
        vendor: Name,
        account: String,
    },
    #[error("`{host}` cannot run on `{on}`, which has no `{provider}`")]
    Unhosted {
        host: Name,
        on: Name,
        provider: Name,
    },
    #[error("the locket's events are on `{from}`, not on `{to}`")]
    Moved { from: Name, to: Name },
    #[error("the machine of `{host}` is in `{place}`, and does not move")]
    Remade { host: Name, place: String },
    #[error("`{component}` is placed on unknown host `{host}`")]
    UnknownHost { component: Name, host: Name },
}

impl Error {
    /// Returns a suggestion for fixing the files, printed after the error as `help:`.
    #[must_use]
    pub fn help(&self) -> Option<String> {
        match self {
            Error::NoDatabase => Some("name its host: `database = \"<host>\";`".to_owned()),
            Error::NoStorage => Some(
                "name it: `storage = \"gs://<bucket>\";` or `\"file:///srv/locket\"`".to_owned(),
            ),
            Error::Folderless(vendor) => Some(format!(
                "name their folder: `accounts.{vendor} = ./accounts/{vendor};`"
            )),
            Error::Unsealed(file) => Some(format!("seal it: `locket seal {file}`")),
            Error::NoBuilder => Some("name its host: `builder = \"<host>\";`".to_owned()),
            Error::Unhosted { host, provider, .. } => Some(format!(
                "name a Mac of the locket in `hosts.{host}.{provider}.host`"
            )),
            Error::Remade { host, .. } => Some(format!(
                "to make it elsewhere, remove `{host}`, deploy, and add it again: its disk is deleted then"
            )),
            Error::Unrelayed(_) => {
                Some("name a host of a Linux platform as the `proxy`".to_owned())
            }
            Error::Handler(_) => Some("send requests through `wasi:http/client`".to_owned()),
            _ => None,
        }
    }
}

/// What a host needs a provider for, which [`Error::Unprovided`] names.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Need {
    Machine,
    Bucket(String),
}

impl fmt::Display for Need {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Need::Machine => f.write_str("its machine"),
            Need::Bucket(bucket) => write!(f, "its bucket `{bucket}`"),
        }
    }
}
