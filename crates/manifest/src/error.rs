//! Errors that prevent the files from producing a declaration.

use std::fmt;
use std::path::PathBuf;

use schema::edge::Conflict;
use schema::{Hostname, Interface, Name, ParseError, TopicName};

use crate::{SecretFile, SecretName};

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
    /// The files declare no locket with the name.
    #[error("no locket `{0}`")]
    NoLocket(Name),
    /// The files declare several lockets, and none was named.
    #[error("multiple lockets: {}", .0.iter().map(Name::as_str).collect::<Vec<_>>().join(", "))]
    Several(Vec<Name>),
    /// The locket declares no host, or more than one, with the role `database`, the database's
    /// primary; the hosts it declares with the role.
    #[error("expected one host with the role `database`, found {}", found(.0))]
    Databases(Vec<Name>),
    /// A host's platform has no builder, so its system is not built.
    #[error("no builder for the platform of `{0}`")]
    Unbuildable(Name),
    /// The locket has apps but no builder.
    #[error("apps are configured but no host has the role `builder`")]
    NoBuilder,
    /// A builder has not exactly one component that serves its builds, which exports
    /// `locket:nix/cache`.
    #[error("failed to find the one component that serves the builds of `{host}`")]
    Uncached {
        /// The builder.
        host: Name,
        /// Whether none or several export `locket:nix/cache`.
        #[source]
        source: Box<schema::declaration::Unexported>,
    },
    /// An app has the name of a component of locket's release, or of a native component.
    #[error("app name `{0}` is reserved for a component of locket")]
    Reserved(Name),
    /// A host has the name of the operator's site, [`OPERATOR`](schema::OPERATOR), which a
    /// principal's text and the seeds of the operator's components use.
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
    /// A module's hostname is served on a port, but no host is an edge to serve it.
    #[error("hostname `{0}` needs an edge, but no host has the role `edge`")]
    Edgeless(Hostname),
    /// A unit of a host's `locket.egress` reaches the internet through an edge, but no host is an
    /// edge.
    #[error(
        "unit `{unit}` of `{host}` reaches the internet through an edge, but no host has the role `edge`"
    )]
    Unproxied {
        /// The host.
        host: Name,
        /// The unit.
        unit: Name,
    },
    /// The locket declares a relay, which the first edge that runs NixOS serves, but no edge
    /// runs NixOS.
    #[error("relay `{0}` is served by an edge that runs NixOS, but no edge does")]
    Unrelayed(Hostname),
    /// A module declares an address record for a served name. A served name's addresses are
    /// those of the edges.
    #[error("hostname `{0}` is served by the edge and cannot have its own address records")]
    Addressed(Hostname),
    /// A topic is declared twice, by two components or by a component and locket itself.
    #[error("topic `{0}` is defined more than once")]
    DefinedTwice(TopicName),
    /// A component's grants or imports are refused: an app is granted `unsafe` or `sockets`,
    /// imports `wasi:http/handler` or one of locket's interfaces other than `locket:database/read`,
    /// `locket:database/write` and `locket:key`, or is granted to write one of locket's topics; or
    /// a component's world imports `locket:kernel/programs` without the grant `unsafe`.
    #[error("{}", refused(.component, .grant))]
    Refused {
        /// The component.
        component: Name,
        /// What is refused.
        grant: Refusal,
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
    /// A host has sealed files, buckets or guests, but does not run exactly one component that
    /// switches it, which places their files: one whose grant writes `locket.switch`.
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
    /// A host is a guest of a Mac and also has a provider's machine.
    #[error("`{0}` is a guest, so it has no provider's `machine`")]
    Guested(Name),
    /// A host that is not NixOS has a provider's machine, which is created from an image, and
    /// only a NixOS host has one.
    #[error("`{0}` is not NixOS, so it has no provider's `machine`")]
    Imageless(Name),
    /// A provider returned access to a bucket, or for a writer of it, that the declaration does
    /// not configure.
    #[error("unknown bucket `{bucket}` in the access returned by its provider")]
    UnknownBucket {
        /// The host the access names, or none for the locket's bucket.
        host: Option<String>,
        /// The bucket the access names.
        bucket: String,
    },
    /// A host's machine or bucket names an account that is not an account of
    /// `accounts.<vendor>`.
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
    /// The locket's first deploy needs a guest that does not respond, as the database's host or
    /// a replica. The database begins only once its host and every replica respond, and the
    /// guest's Mac creates it only when it switches, which needs the database.
    #[error("a first deploy cannot create the guest `{guest}`, which the database needs")]
    Uncreated {
        /// The guest.
        guest: Name,
        /// The Mac that runs it.
        mac: Name,
    },
    /// The files make the database's host one that is neither the running declaration's nor
    /// one of its replicas: its store does not follow the primary's, so as the primary it would
    /// begin another history.
    #[error("cannot move the database from `{from}` to `{to}`, which is not its replica")]
    Unreplicated {
        /// The running declaration's database host.
        from: Name,
        /// The host the files make the database's.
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
    /// A WebAssembly component imports an interface of a package that is exported by no
    /// component, or by several.
    #[error("`{component}` imports `{interface}`, but no single component exports it")]
    Unrouted {
        /// The component.
        component: Name,
        /// The interface it imports.
        interface: Interface,
    },
    /// A component runs on a host that the locket does not declare.
    #[error("`{component}` is placed on unknown host `{host}`")]
    UnknownHost {
        /// The component.
        component: Name,
        /// The host.
        host: Name,
    },
    /// A component is granted a topic that the declaration does not contain.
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
            Error::Several(_) => Some("name the locket on the command line".to_owned()),
            Error::Unsealed { secret, .. } => Some(format!(
                "run `locket seal modules/<module>/<part>/secrets/{secret}.secret`"
            )),
            Error::Unprovided { vendor, .. } => {
                Some(format!("configure an account in `accounts.{vendor}`"))
            }
            Error::Unaccounted {
                vendor, account, ..
            } => Some(format!(
                "configure the account `{account}` in `accounts.{vendor}`"
            )),
            Error::Unhosted { guest, .. } => Some(format!(
                "name a host of platform `aarch64-darwin` in `hosts.{guest}.guest.host`"
            )),
            Error::Unrelayed(_) => {
                Some("give a host of a Linux platform the role `edge`".to_owned())
            }
            Error::Unzoned(_) => {
                Some("configure the zone's account in `accounts.<vendor>`".to_owned())
            }
            Error::Uncreated { guest, mac } => Some(format!(
                "create `{guest}` first: on `{mac}`, run `locket key credential {guest} \
                 /run/secrets/{guest}.cred`, then switch `{mac}`"
            )),
            Error::Unreplicated { to, .. } => Some(format!(
                "give `{to}` the role `replica` and deploy, then move the role `database` to it"
            )),
            Error::Refused {
                grant: Refusal::Handler,
                ..
            } => Some("send requests through `wasi:http/client`".to_owned()),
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

/// What the files refuse a component ([`Error::Refused`]).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Refusal {
    /// The grant `unsafe`, the host, to an app.
    Unsafe,
    /// The grant `sockets`, the host's network, to an app.
    Sockets,
    /// An import of `locket:kernel/programs` by a component without the grant `unsafe`.
    Proc,
    /// An app's import of `wasi:http/handler`, as WASI's `middleware` world has, which the kernel
    /// links for no component.
    Handler,
    /// An app's import of one of locket's interfaces other than `locket:database/read`,
    /// `locket:database/write` and `locket:key`.
    Import(Interface),
    /// An app's export of one of locket's interfaces, which would receive requests meant for a
    /// release component, such as the operator's shell.
    Export(Interface),
    /// A grant to an app to write one of locket's topics.
    Write(TopicName),
}

/// Returns the message of [`Error::Refused`] for `component` and `grant`.
fn refused(component: &Name, grant: &Refusal) -> String {
    match grant {
        Refusal::Unsafe => format!("app `{component}` is granted `unsafe`, which no app may have"),
        Refusal::Sockets => {
            format!("app `{component}` is granted `sockets`, which no app may have")
        }
        Refusal::Proc => {
            format!(
                "`{component}` imports `locket:kernel/programs`, which requires the grant `unsafe`"
            )
        }
        Refusal::Handler => {
            format!("app `{component}` imports `wasi:http/handler`, which no component may import")
        }
        Refusal::Import(interface) => {
            format!("app `{component}` imports `{interface}`, which no app may import")
        }
        Refusal::Export(interface) => {
            format!("app `{component}` exports `{interface}`, which no app may export")
        }
        Refusal::Write(topic) => {
            format!("app `{component}` is granted to write `{topic}`, which no app may write")
        }
    }
}

/// Returns `hosts` as a message names them: `none`, or their names.
fn found(hosts: &[Name]) -> String {
    if hosts.is_empty() {
        return "none".to_owned();
    }
    let names: Vec<&str> = hosts.iter().map(Name::as_str).collect();
    names.join(", ")
}
