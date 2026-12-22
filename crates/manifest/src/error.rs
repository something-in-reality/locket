//! Errors that prevent the files from producing a declaration.

use std::fmt;
use std::path::PathBuf;

use schema::edge::Conflict;
use schema::{Hostname, Name, ParseError, TopicName};

use crate::{SecretFile, SecretName, Unconnectable};

/// An error that prevents the files from producing a declaration, or that means what they
/// specify cannot be applied.
#[derive(Debug, thiserror::Error)]
pub enum Error {
    /// A component's source does not read: its WIT does not resolve to one world, or a file
    /// cannot be read.
    #[error("failed to read `{}`", .path.display())]
    Unread {
        /// The file or directory.
        path: PathBuf,
        /// Why it does not read: the WIT parser's error, or the file's.
        #[source]
        source: Box<dyn std::error::Error + Send + Sync>,
    },
    /// A TOML file is not TOML.
    #[error("invalid TOML in `{file}` at line {line}: {message}")]
    Syntax {
        /// The file.
        file: String,
        /// The line at which parsing stopped, counting from 1.
        line: usize,
        /// The parser's error message.
        message: String,
    },
    /// A key of a TOML file has a value its grammar rejects, or is unknown.
    #[error("invalid `{key}` in `{file}`: {message}")]
    Value {
        /// The file.
        file: String,
        /// The key, such as `hosts.exeter.platform`, or the file's name for the top level.
        key: String,
        /// What the grammar expects, and the key's value.
        message: String,
    },
    /// Text does not parse as the value it names, such as a secret's name or path, a user's
    /// name, a module's part, or a component's place.
    #[error(transparent)]
    Parse(#[from] ParseError),
    /// A host lists `root` as a user, whom no one calls as.
    #[error("`{0}` lists `root` as a user")]
    Root(Name),
    /// The files name no host for the database.
    #[error("the locket has no `database`")]
    NoDatabase,
    /// The locket has hosts or apps to build, but no builder.
    #[error("the locket has no `builder`")]
    NoBuilder,
    /// The builder has not exactly one component that serves its builds, which exports
    /// `locket:builder/store`.
    #[error("failed to find the one component that serves the builds of `{host}`")]
    Unserved {
        /// The builder.
        host: Name,
        /// Whether none or several export `locket:builder/store`.
        #[source]
        source: Box<schema::declaration::Unexported>,
    },
    /// An app has the name of a component of locket's release or of a native component, or
    /// `locket`, whose topics are the release's.
    #[error("app name `{0}` is reserved for locket")]
    Reserved(Name),
    /// A host has the name of the operator's site, [`OPERATOR`](schema::OPERATOR), which a
    /// caller's text and the seeds of the operator's components use.
    #[error("host name `{0}` is reserved for the operator's site")]
    ReservedHost(Name),
    /// An app's `component.toml` specifies where it runs; for an app, only the locket's file
    /// may specify that.
    #[error("unexpected key `runs` in `component.toml` of app `{0}`")]
    Runs(Name),
    /// The hostnames that the apps and the hosts' modules serve do not form the edges' port
    /// table: a hostname is served twice, on port 80, or raw on a port with another hostname.
    #[error(transparent)]
    Served(#[from] Conflict),
    /// An app or a module serves a hostname, but the locket has no edge to serve it at.
    #[error("hostname `{0}` is served at the edge, but the locket has no `edge`")]
    Edgeless(Hostname),
    /// A unit of a host's `locket.egress` reaches the internet through the edge, but the locket has
    /// none.
    #[error(
        "unit `{unit}` of `{host}` reaches the internet through the edge, but the locket has no `edge`"
    )]
    Unproxied {
        /// The host.
        host: Name,
        /// The unit.
        unit: Name,
    },
    /// The locket configures a relay, which the edge serves where it runs NixOS, but it has no edge
    /// or a Mac is it.
    #[error("relay `{0}` is served by an edge that runs NixOS, and the locket has none")]
    Unrelayed(Hostname),
    /// A module declares an address record for a served name. A served name's addresses are
    /// those of the edge.
    #[error("hostname `{0}` is served by the edge and cannot have its own address records")]
    Addressed(Hostname),
    /// A topic is declared twice, by two components or by a component and locket itself.
    #[error("topic `{0}` is defined more than once")]
    DefinedTwice(TopicName),
    /// A component cannot be connected for an interface it calls.
    #[error("`{component}` cannot be connected for `{interface}`")]
    Unconnectable {
        /// The component.
        component: Name,
        /// The interface, as the component's world or its `component.toml` names it.
        interface: String,
        /// Why not.
        #[source]
        reason: Unconnectable,
    },
    /// A component's world imports `wasi:http/handler`, as WASI's `middleware` world does, which
    /// the kernel links for no component.
    #[error("`{0}` imports `wasi:http/handler`, which no component may import")]
    Handler(Name),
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
    /// A host has sealed files, buckets or guests, but does not run exactly one component that
    /// switches it, which places their files: one that writes `locket.switch`.
    #[error("`{host}` does not run exactly one component that switches it, which places {need}")]
    Unswitched {
        /// The host.
        host: Name,
        /// What the component would place.
        need: Need,
    },
    /// A host writes to a bucket, but the locket declares no relay to issue tokens to its
    /// writers.
    #[error("`{0}` writes to a bucket, but the locket has no `relay` to issue its tokens")]
    Unissued(Name),
    /// A host's machine or bucket is created by a vendor that no component provides, because no
    /// provider runs where the locket configures an account of that vendor.
    #[error("`{host}` needs an account for `{vendor}`, which provides {need}")]
    Unprovided {
        /// The host.
        host: Name,
        /// The vendor.
        vendor: Name,
        /// What the vendor's provider would create.
        need: Need,
    },
    /// A host that is not NixOS has a `machine`, which is made from an image, and only a NixOS host
    /// has one.
    #[error("`{0}` is not NixOS, so nothing makes its `machine`")]
    Imageless(Name),
    /// A provider returned access to a bucket, or for a writer of it, that the declaration does
    /// not configure.
    #[error("unknown bucket `{bucket}` in the access returned by its provider")]
    UnknownBucket {
        /// The host the access names, if any.
        host: Option<String>,
        /// The bucket the access names.
        bucket: String,
    },
    /// A host's bucket names an account that is not an account of `accounts.<vendor>`, nor that of
    /// a machine.
    #[error("unknown account `{vendor} {account}` for `{host}`")]
    Unaccounted {
        /// The host.
        host: Name,
        /// The vendor.
        vendor: Name,
        /// The account named by the machine.
        account: String,
    },
    /// A guest names as its host no Mac of its locket.
    #[error("guest `{guest}` names `{host}`, which is no Mac of its locket")]
    Unhosted {
        /// The guest.
        guest: Name,
        /// The host it names.
        host: Name,
    },
    /// The evaluation of a Mac names no path for the credential of one of its guests, where its
    /// `nix-darwin` places it.
    #[error("the evaluation of `{mac}` names no path for the credential of its guest `{guest}`")]
    Uncredentialed {
        /// The Mac.
        mac: Name,
        /// The guest.
        guest: Name,
    },
    /// The locket's first deploy needs a guest that does not respond, as the database's host. The
    /// guest's Mac creates it only when it switches, which needs the database.
    #[error("a first deploy cannot create the guest `{guest}`, which the database needs")]
    Uncreated {
        /// The guest.
        guest: Name,
        /// The Mac that runs it.
        mac: Name,
    },
    /// The files name another host for the database than the running declaration's, whose disk has
    /// the locket's events.
    #[error("the locket's events are on `{from}`, not on `{to}`")]
    Moved {
        /// The running declaration's database host.
        from: Name,
        /// The host the files name.
        to: Name,
    },
    /// A DNS name's records belong to no zone, because no account of a vendor that publishes
    /// names is a suffix of the name.
    #[error("no DNS zone for `{0}`")]
    Unzoned(Hostname),
    /// A name points at no host with a public address, and at no host whose addresses are
    /// awaited.
    #[error("hostname `{0}` points at no host with a public address")]
    Unaddressed(Hostname),
    /// A component runs on a host that the locket does not declare.
    #[error("`{component}` is placed on unknown host `{host}`")]
    UnknownHost {
        /// The component.
        component: Name,
        /// The host.
        host: Name,
    },
    /// A component is connected for a topic that the declaration does not contain.
    #[error("`{component}` is connected for unknown topic `{topic}`")]
    UnknownTopic {
        /// The component.
        component: Name,
        /// The topic.
        topic: String,
    },
}

impl Error {
    /// Returns a suggestion for fixing the files, printed after the error as `help:`.
    #[must_use]
    pub fn help(&self) -> Option<String> {
        match self {
            Error::NoDatabase => Some("name its host: `database = \"<host>\";`".to_owned()),
            Error::NoBuilder => Some("name its host: `builder = \"<host>\";`".to_owned()),
            Error::Unhosted { guest, .. } => Some(format!(
                "name a host of platform `aarch64-darwin` in `hosts.{guest}.machine.hypervisor.host`"
            )),
            Error::Unrelayed(_) => Some("name a host of a Linux platform as the `edge`".to_owned()),
            Error::Unzoned(_) => {
                Some("configure the zone's account in `accounts.<vendor>`".to_owned())
            }
            Error::Uncreated { guest, mac } => Some(format!(
                "create `{guest}` first: on `{mac}`, run `locket key credential {guest} \
                 <directory>`, install its `locket.cred` at `/run/secrets/{guest}.cred`, then \
                 switch `{mac}`"
            )),
            Error::Handler(_) => Some("send requests through `wasi:http/client`".to_owned()),
            _ => None,
        }
    }
}

/// What a host needs a component or a provider for, which [`Error::Unswitched`] and
/// [`Error::Unprovided`] name.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Need {
    /// Its machine, which a vendor's provider creates.
    Machine,
    /// Its bucket of this name, which a vendor's provider creates, and whose access the
    /// component that switches the host places.
    Bucket(String),
    /// Its sealed files, which the component that switches it places.
    Secrets,
    /// The credential of its guest of this name, which the component that switches it places.
    Guest(Name),
}

impl fmt::Display for Need {
    /// Writes what is needed: `its machine`, `its bucket `backup``.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Need::Machine => f.write_str("its machine"),
            Need::Bucket(bucket) => write!(f, "its bucket `{bucket}`"),
            Need::Secrets => f.write_str("its sealed files"),
            Need::Guest(guest) => write!(f, "the credential of its guest `{guest}`"),
        }
    }
}
