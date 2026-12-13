//! Errors that prevent the files from producing a declaration.

use schema::{Hostname, Name, TopicName};

use crate::{SecretFile, SecretName};

/// An error that prevents the files from producing a declaration, or that means what they
/// specify cannot be applied.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum Error {
    /// A file is not TOML.
    #[error("invalid TOML in `{file}` at line {line}: {message}")]
    Syntax {
        /// The file.
        file: String,
        /// The line at which parsing stopped, counting from 1.
        line: usize,
        /// The parser's error message.
        message: String,
    },
    /// A key has a value its grammar rejects, or a file contains an unknown key.
    #[error("invalid `{key}` in `{file}`: {message}")]
    Value {
        /// The file.
        file: String,
        /// The key, such as `hosts.exeter.platform`, or the file's name for the top level.
        key: String,
        /// What the grammar expects, and the key's value.
        message: String,
    },
    /// A word does not match its grammar.
    #[error("{0}")]
    Grammar(String),
    /// A path in the files is not a file of the locket.
    #[error("unexpected file `{0}` in the locket's directory")]
    Unknown(String),
    /// The directory contains both `locket.toml` and a chain, or neither.
    #[error("expected either `locket.toml` or `chain/<name>.toml` files")]
    Lockets,
    /// `locket.toml` does not set a name, or a chain's file sets one.
    #[error("`{0}` names its locket incorrectly")]
    Named(String),
    /// The files declare no locket with the name.
    #[error("no locket `{0}`")]
    NoLocket(Name),
    /// The files declare several lockets, and none was named.
    #[error("multiple lockets: {}", .0.iter().map(Name::as_str).collect::<Vec<_>>().join(", "))]
    Several(Vec<Name>),
    /// The locket declares no host with the role `log`.
    #[error("no host has the role `log`")]
    NoLogs,
    /// A host's platform has no builder, so its system is not built.
    #[error("no builder for the platform of `{0}`")]
    Unbuildable(Name),
    /// The locket has apps but no builder.
    #[error("apps are configured but no host has the role `builder`")]
    NoBuilder,
    /// An app has the name of a component of locket's release, or of a native component.
    #[error("app name `{0}` is reserved for a component of locket")]
    Reserved(Name),
    /// An app's `component.toml` specifies where it runs; for an app, only `locket.toml` may
    /// specify that.
    #[error("unexpected key `runs` in `component.toml` of app `{0}`")]
    Runs(Name),
    /// A hostname is served twice: by two apps, two hosts' modules, or an app and a module.
    #[error("hostname `{0}` is served more than once")]
    ServedTwice(Hostname),
    /// A module's hostname is served on a port, or the locket declares a relay, but no host is an
    /// edge to serve it.
    #[error("hostname `{0}` needs an edge, but no host has the role `edge`")]
    Edgeless(Hostname),
    /// A module serves a name on port 80, which the edge uses for its redirect to HTTPS.
    #[error("hostname `{0}` uses port 80, which is reserved for the HTTPS redirect")]
    Redirected(Hostname),
    /// A module declares an address record for a served name. A served name's addresses are
    /// those of the edges.
    #[error("hostname `{0}` is served by the edge and cannot have its own address records")]
    Addressed(Hostname),
    /// A topic is declared twice, by two components or by a component and locket itself.
    #[error("topic `{0}` is defined more than once")]
    StatedTwice(TopicName),
    /// A component's grant names a setting that has no value.
    #[error("grant of `{component}` refers to unset setting `{setting}`")]
    Unset {
        /// The component.
        component: Name,
        /// The setting.
        setting: String,
    },
    /// A component's `sockets` grant names a setting whose value is not a port.
    #[error("grant of `{component}` refers to setting `{setting}`, which is `{value}`, not a port")]
    Port {
        /// The component.
        component: Name,
        /// The setting.
        setting: String,
        /// The setting's value.
        value: String,
    },
    /// A component sets a setting that the kernel provides.
    #[error("`{component}` sets `{setting}`, which is reserved for locket")]
    Settled {
        /// The component.
        component: Name,
        /// The setting.
        setting: String,
    },
    /// A unit of a host reads a sealed file that no part of the host contains.
    #[error("secret `{secret}` read by `{host}` not found in any of its modules")]
    Unsealed {
        /// The host.
        host: Name,
        /// The secret.
        secret: SecretName,
    },
    /// A host reads a secret that is contained in more than one of the files it may read it
    /// from.
    #[error("secret `{secret}` read by `{host}` is in more than one file: {}", .files.iter().map(ToString::to_string).collect::<Vec<_>>().join(", "))]
    SealedTwice {
        /// The host.
        host: Name,
        /// The secret.
        secret: SecretName,
        /// The files.
        files: Vec<SecretFile>,
    },
    /// A host reads sealed files, but no component on it places them.
    #[error("`{0}` reads secrets but runs no component that writes them")]
    Unopened(Name),
    /// No existing credential belongs to a host.
    #[error("no credential for `{0}`")]
    Unkeyed(Name),
    /// A host configures a bucket twice, in `locket.buckets` and as its `objects`.
    #[error("bucket `{bucket}` is configured twice on `{host}`")]
    BucketTwice {
        /// The host.
        host: Name,
        /// The bucket.
        bucket: String,
    },
    /// A host writes to a bucket, but the locket declares no relay to issue tokens to its
    /// writers.
    #[error("`{0}` writes to a bucket, but the locket has no `relay` to issue its tokens")]
    Unissued(Name),
    /// A host's machine is created by a vendor that no component provides, because no provider
    /// runs where the files declare an account of that vendor.
    #[error("no account for `{vendor}`, the machine provider of `{host}`")]
    Unprovided {
        /// The host.
        host: Name,
        /// The vendor.
        vendor: Name,
    },
    /// A provider returned access to a bucket that the declaration does not configure.
    #[error("unknown bucket `{bucket}` of `{host}` in the access returned by its provider")]
    UnknownBucket {
        /// The host the access names.
        host: String,
        /// The bucket the access names.
        bucket: String,
    },
    /// A host's machine or bucket names an account that is neither a file under
    /// `accounts/<vendor>/` nor, for a machine, a host of its locket.
    #[error("unknown account `{vendor} {account}` for `{host}`")]
    Unaccounted {
        /// The host.
        host: Name,
        /// The vendor.
        vendor: Name,
        /// The account named by the machine.
        account: String,
    },
    /// A DNS name's records belong to no zone, because no account of a vendor that publishes
    /// names is a suffix of the name.
    #[error("no DNS zone for `{0}`")]
    Unzoned(Hostname),
    /// A name points at no host with a public address, and at no host whose addresses are
    /// awaited.
    #[error("hostname `{0}` points at no host with a public address")]
    Unaddressed(Hostname),
    /// A WebAssembly component imports an interface of a package that is exported by no
    /// component, or by several.
    #[error("`{component}` imports `{interface}`, but no single component exports it")]
    Unrouted {
        /// The component.
        component: Name,
        /// The interface it imports.
        interface: String,
    },
    /// A component runs on a host that the locket does not declare.
    #[error("`{component}` is placed on unknown host `{host}`")]
    UnknownHost {
        /// The component.
        component: Name,
        /// The host.
        host: Name,
    },
    /// A component is granted a topic or a container that the declaration does not contain.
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
                "add `accounts/{vendor}/{account}.toml`, or name a host of the locket"
            )),
            Error::Unzoned(_) => Some("add the zone's account under `accounts/<vendor>/`".to_owned()),
            _ => None,
        }
    }
}
