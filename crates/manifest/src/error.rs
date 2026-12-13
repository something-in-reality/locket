//! Why the files state no declaration.

use schema::{Hostname, Name, TopicName};

use crate::{SecretFile, SecretName};

/// Why the files state no declaration, or what they state cannot be done.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum Error {
    /// A file is not TOML.
    #[error("invalid TOML in `{file}` at line {line}: {message}")]
    Syntax {
        /// The file.
        file: String,
        /// The line, from 1, the parse stopped at.
        line: usize,
        /// What the parse refused.
        message: String,
    },
    /// A key holds what its grammar refuses, or a file holds a key it does not know.
    #[error("invalid `{key}` in `{file}`: {message}")]
    Value {
        /// The file.
        file: String,
        /// The key, as `hosts.exeter.platform`; the file's name for its top level.
        key: String,
        /// What the grammar expects, and what the key holds.
        message: String,
    },
    /// A word is not of its grammar.
    #[error("{0}")]
    Grammar(String),
    /// A path of the files is of no file of the locket.
    #[error("unexpected file `{0}` in the locket's directory")]
    Unknown(String),
    /// The directory states both `locket.toml` and a chain, or neither.
    #[error("expected either `locket.toml` or `chain/<name>.toml` files")]
    Lockets,
    /// `locket.toml` states no name, or a chain's file states one.
    #[error("`{0}` names its locket incorrectly")]
    Named(String),
    /// The files state no locket of the name.
    #[error("no locket `{0}`")]
    NoLocket(Name),
    /// The files state several lockets, and none is named.
    #[error("multiple lockets: {}", .0.iter().map(Name::as_str).collect::<Vec<_>>().join(", "))]
    Several(Vec<Name>),
    /// The locket states no host of the role `log`.
    #[error("no host has the role `log`")]
    NoLogs,
    /// A host's platform has no builder, so its system is not built.
    #[error("no builder for the platform of `{0}`")]
    Unbuildable(Name),
    /// The locket has apps, and no builder.
    #[error("apps are configured but no host has the role `builder`")]
    NoBuilder,
    /// An app is named as a component of locket's release, or as a native one.
    #[error("app name `{0}` is reserved for a component of locket")]
    Reserved(Name),
    /// An app's `component.toml` states where it runs, which `locket.toml` states of an app.
    #[error("unexpected key `runs` in `component.toml` of app `{0}`")]
    Runs(Name),
    /// A hostname is served twice: by two apps, two hosts' modules, or an app and a module.
    #[error("hostname `{0}` is served more than once")]
    ServedTwice(Hostname),
    /// A module's hostname is served on a port, or the locket states a relay, and no host is an
    /// edge, which serves it.
    #[error("hostname `{0}` needs an edge, but no host has the role `edge`")]
    Edgeless(Hostname),
    /// A module serves a name on port 80, which the edge's redirect to HTTPS holds.
    #[error("hostname `{0}` uses port 80, which is reserved for the HTTPS redirect")]
    Redirected(Hostname),
    /// A module states an address record of a name something serves, whose addresses are the
    /// edges'.
    #[error("hostname `{0}` is served by the edge and cannot have its own address records")]
    Addressed(Hostname),
    /// A topic is stated twice: by two components, or by a component and locket itself.
    #[error("topic `{0}` is defined more than once")]
    StatedTwice(TopicName),
    /// A component's grant names a setting that holds no value.
    #[error("grant of `{component}` refers to unset setting `{setting}`")]
    Unset {
        /// The component.
        component: Name,
        /// The setting.
        setting: String,
    },
    /// A component's `sockets` grant names a setting that holds no port.
    #[error("grant of `{component}` refers to setting `{setting}`, which is `{value}`, not a port")]
    Port {
        /// The component.
        component: Name,
        /// The setting.
        setting: String,
        /// What it holds.
        value: String,
    },
    /// A component states a setting the kernel gives.
    #[error("`{component}` sets `{setting}`, which is reserved for locket")]
    Settled {
        /// The component.
        component: Name,
        /// The setting.
        setting: String,
    },
    /// A unit of a host reads a sealed file no part of the host holds.
    #[error("secret `{secret}` read by `{host}` not found in any of its modules")]
    Unsealed {
        /// The host.
        host: Name,
        /// The secret.
        secret: SecretName,
    },
    /// A host reads a secret several of the files it may be read from hold.
    #[error("secret `{secret}` read by `{host}` is in more than one file: {}", .files.iter().map(ToString::to_string).collect::<Vec<_>>().join(", "))]
    SealedTwice {
        /// The host.
        host: Name,
        /// The secret.
        secret: SecretName,
        /// The files.
        files: Vec<SecretFile>,
    },
    /// A host reads sealed files, and no component on it places them.
    #[error("`{0}` reads secrets but runs no component that writes them")]
    Unopened(Name),
    /// A host has no credential in what exists.
    #[error("no credential for `{0}`")]
    Unkeyed(Name),
    /// A host states a bucket twice: in `locket.buckets` and as its `objects`.
    #[error("bucket `{bucket}` is configured twice on `{host}`")]
    BucketTwice {
        /// The host.
        host: Name,
        /// The bucket.
        bucket: String,
    },
    /// A host writes a bucket, and the locket states no relay, which issues its writers' tokens.
    #[error("`{0}` writes to a bucket, but the locket has no `relay` to issue its tokens")]
    Unissued(Name),
    /// A host's machine is made by a vendor no component provides: none runs where the files
    /// state an account of it.
    #[error("no account for `{vendor}`, the machine provider of `{host}`")]
    Unprovided {
        /// The host.
        host: Name,
        /// The vendor.
        vendor: Name,
    },
    /// A host's machine names an account that is no file under `accounts/<vendor>/` and no host
    /// of its locket.
    #[error("unknown account `{account}` for the machine of `{host}`")]
    Unaccounted {
        /// The host.
        host: Name,
        /// The vendor.
        vendor: Name,
        /// The account it names.
        account: String,
    },
    /// A DNS name's records go to no zone: no account of a vendor that publishes names is a
    /// suffix of it.
    #[error("no DNS zone for `{0}`")]
    Unzoned(Hostname),
    /// A name points at no host with a public address, and at none whose addresses are awaited.
    #[error("hostname `{0}` points at no host with a public address")]
    Unaddressed(Hostname),
    /// A WebAssembly component imports an interface of a package that no component, or
    /// several, export.
    #[error("`{component}` imports `{interface}`, but no single component exports it")]
    Unrouted {
        /// The component.
        component: Name,
        /// The interface it imports.
        interface: String,
    },
    /// A component runs on a host the locket does not state.
    #[error("`{component}` is placed on unknown host `{host}`")]
    UnknownHost {
        /// The component.
        component: Name,
        /// The host.
        host: Name,
    },
    /// A component is granted a topic or a container the declaration does not state.
    #[error("`{component}` is granted unknown topic `{topic}`")]
    UnknownTopic {
        /// The component.
        component: Name,
        /// The topic.
        topic: TopicName,
    },
}

impl Error {
    /// Returns a suggestion for fixing the files, printed after the error as `help:`.
    #[must_use]
    pub fn help(&self) -> Option<String> {
        match self {
            Error::Named(_) => Some(
                "`locket.toml` sets `name` under `[locket]`; a chain file is named by its file stem"
                    .to_owned(),
            ),
            Error::Several(_) => Some("name the locket on the command line".to_owned()),
            Error::Unsealed { secret, .. } => Some(format!(
                "run `locket seal modules/<module>/<part>/secrets/{secret}.secret`"
            )),
            Error::Unprovided { vendor, .. } => {
                Some(format!("add an account under `accounts/{vendor}/`"))
            }
            Error::Unaccounted {
                vendor, account, ..
            } => Some(format!(
                "add `accounts/{vendor}/{account}.toml`, or set `account` to a host of the locket"
            )),
            Error::Unzoned(_) => Some("add the zone's account under `accounts/<vendor>/`".to_owned()),
            _ => None,
        }
    }
}
