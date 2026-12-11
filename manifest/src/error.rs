//! Why the files state no declaration.

use schema::declaration::Use;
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
    #[error("`{0}` is no file of a locket")]
    Unknown(String),
    /// The directory states both `locket.toml` and a chain, or neither.
    #[error("expected `locket.toml` or a chain of `chain/<name>.toml`")]
    Lockets,
    /// `locket.toml` states no name, or a chain's file states one.
    #[error(
        "`{0}` names a locket the wrong way: `locket.toml` states its name, a chain's file is named by its stem"
    )]
    Named(String),
    /// The files state no locket of the name.
    #[error("no locket `{0}`")]
    NoLocket(Name),
    /// The files state several lockets, and none is named.
    #[error("several lockets: {}", .0.iter().map(Name::as_str).collect::<Vec<_>>().join(", "))]
    Several(Vec<Name>),
    /// The locket states no host of the role `log`.
    #[error("no host is of the role `log`")]
    NoLogs,
    /// A host's platform has no builder, so its system is not built.
    #[error("`{0}`'s platform has no builder")]
    Unbuildable(Name),
    /// The locket has apps, and no builder.
    #[error("no host is a builder, so no app is built")]
    NoBuilder,
    /// An app is named as a component of locket's release, or as a native one.
    #[error("`{0}` is a component of locket, which an app is not named as")]
    Reserved(Name),
    /// An app's `component.toml` states where it runs, which `locket.toml` states of an app.
    #[error("`{0}`'s `component.toml` states `runs`, which `locket.toml` states of an app")]
    Runs(Name),
    /// A hostname is served twice: by two apps, two hosts' modules, or an app and a module.
    #[error("the hostname `{0}` is served twice")]
    ServedTwice(Hostname),
    /// A module's hostname is served on a port, or the locket states a relay, and no host is an
    /// edge, which serves it.
    #[error("`{0}` is served at the edge, and no host is an edge")]
    Edgeless(Hostname),
    /// A module serves a name on port 80, which the edge's redirect to HTTPS holds.
    #[error("`{0}` is served on port 80, which the edge's redirect holds")]
    Redirected(Hostname),
    /// A module states an address record of a name something serves, whose addresses are the
    /// edges'.
    #[error("`{0}` is served, so its address records are the edges'")]
    Addressed(Hostname),
    /// A topic is stated twice: by two components, or by a component and locket itself.
    #[error("the topic `{0}` is stated twice")]
    StatedTwice(TopicName),
    /// A component's grant names a setting that holds no value.
    #[error("`{component}`'s grant names `{setting}`, which is not set")]
    Unset {
        /// The component.
        component: Name,
        /// The setting.
        setting: String,
    },
    /// A component's `sockets` grant names a setting that holds no port.
    #[error("`{component}`'s grant names `{setting}`, which holds `{value}`, not a port")]
    Port {
        /// The component.
        component: Name,
        /// The setting.
        setting: String,
        /// What it holds.
        value: String,
    },
    /// A component states a setting the kernel or the `locket` command gives.
    #[error("`{component}` states `{setting}`, which locket sets")]
    Settled {
        /// The component.
        component: Name,
        /// The setting.
        setting: String,
    },
    /// A unit of a host reads a sealed file no part of the host holds.
    #[error(
        "`{host}` reads `{secret}`, which no part of it holds: seal `modules/<module>/<part>/secrets/{secret}.secret`"
    )]
    Unsealed {
        /// The host.
        host: Name,
        /// The secret.
        secret: SecretName,
    },
    /// A host reads a secret several of the files it may be read from hold.
    #[error("`{host}` reads `{secret}`, which several files hold: {}", .files.iter().map(ToString::to_string).collect::<Vec<_>>().join(", "))]
    SealedTwice {
        /// The host.
        host: Name,
        /// The secret.
        secret: SecretName,
        /// The files.
        files: Vec<SecretFile>,
    },
    /// A host reads sealed files, and no component on it places them.
    #[error("`{0}` reads sealed files, and no component on it places them")]
    Unopened(Name),
    /// A host has no credential in what exists.
    #[error("`{0}` has no key")]
    Unkeyed(Name),
    /// A host states a bucket twice: in `locket.buckets` and as its `objects`.
    #[error("`{host}` states the bucket `{bucket}` twice")]
    BucketTwice {
        /// The host.
        host: Name,
        /// The bucket.
        bucket: String,
    },
    /// A host writes a bucket, and the locket names no hostname its writers' tokens are issued
    /// at: it states no relay and serves no hostname.
    #[error(
        "`{0}` writes a bucket, and the locket states no relay or hostname to issue its tokens at"
    )]
    Unissued(Name),
    /// A host's machine is made by a vendor no component provides: none runs where the files
    /// state an account of it.
    #[error(
        "`{host}`'s machine is made by `{vendor}`, which no account under `accounts/{vendor}/` provides"
    )]
    Unprovided {
        /// The host.
        host: Name,
        /// The vendor.
        vendor: Name,
    },
    /// A host's machine names an account that is no file under `accounts/<vendor>/` and no host
    /// of its locket.
    #[error(
        "`{host}`'s machine is made in `{account}`, which is no file `accounts/{vendor}/{account}.toml` and no host"
    )]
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
    #[error("no zone holds `{0}`: state its zone under `accounts/<vendor>/`")]
    Unzoned(Hostname),
    /// A name points at no host with a public address, and at none this deploy makes.
    #[error("`{0}` points at no host with a public address")]
    Unaddressed(Hostname),
    /// A WebAssembly component imports an interface of a package that no component, or
    /// several, export.
    #[error("`{component}` imports `{interface}`, which no one component exports")]
    Unrouted {
        /// The component.
        component: Name,
        /// The interface it imports.
        interface: String,
    },
    /// A component runs on a host the locket does not state.
    #[error("`{component}` runs on `{host}`, which is no host")]
    UnknownHost {
        /// The component.
        component: Name,
        /// The host.
        host: Name,
    },
    /// A component is granted a topic or a container the declaration does not state.
    #[error("`{component}` is granted `{topic}`, which is no topic")]
    UnknownTopic {
        /// The component.
        component: Name,
        /// The topic.
        topic: TopicName,
    },
    /// A component is granted to watch a topic, and does not export the handler it would be told
    /// the topic's events through.
    #[error("`{component}` is granted to {how} `{topic}`, and does not export its handler")]
    Unhandled {
        /// The component.
        component: Name,
        /// The topic.
        topic: TopicName,
        /// How it is granted the topic.
        how: Use,
    },
}
