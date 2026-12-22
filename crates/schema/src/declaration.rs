//! `locket.declaration.v8`: the configuration of the whole system, signed by the locket's key.
//!
//! A [`Declaration`] is the locket's file and the worlds, evaluated and built: every host, every
//! component, every topic, and what each component may access. The `locket` command publishes it
//! as the body of an [`Envelope`] ([`Envelope::seal`]): its serial, each host's system, the
//! format of the body, and the locket's key's signature of them. The envelope's layout never
//! changes, so a kernel of any version verifies an envelope and learns each host's system, and
//! reads the body only if it knows its [`FORMAT`] ([`Envelope::open`]). Every kernel applies the
//! latest declaration that is signed by the locket's key and whose serial is greater than the one
//! it has stored.
//!
//! The routes are computed from the declaration alone. A component's [`World`] lists the
//! interfaces it imports and exports; [`route`] binds an import to the single component that
//! exports it, and [`admits`] returns whether a principal may send a request for an interface to
//! a component. Every kernel makes routing and admission decisions with these functions only.
//!
//! [`admits`]: Declaration::admits

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::str::FromStr;

use http::uri::Authority;
use identity::{Format as _, Id, Locket, Sealed, Seed, Signature};
use postcard_schema::Schema;
use postcard_schema::schema::{DataModelType, NamedType, NamedValue};
use serde::{Deserialize, Serialize};
use serde_with::{DisplayFromStr, IfIsHumanReadable, serde_as};
use zeroize::Zeroizing;

use crate::database::{Hash, Put};
use crate::edge::Destination;
use crate::{
    Event, Hostname, Interface, Name, ParseError, Placement, Principal, Result, Retention, Site,
    TopicName, nix,
};

/// The format of the [`Declaration`] this crate reads and writes: the `format` of each
/// [`Envelope`] it seals. A change to the declaration's shape is a new format.
pub const FORMAT: u32 = 1;

/// What every version of locket reads of a declaration, the value of `locket.declaration.v8`
/// whose body is the declaration: its serial, each host's system, the format of the body, the
/// body's BLAKE3 hash, and the locket's key's signature of them. Its layout never changes.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Schema)]
#[cfg_attr(any(test, feature = "test-utils"), derive(proptest_derive::Arbitrary))]
pub struct Envelope {
    /// The serial of the declaration.
    pub serial: u64,
    /// The system of each host that has one, by the host's name.
    pub systems: BTreeMap<Name, System>,
    /// The format of the body ([`FORMAT`] for this crate's).
    pub format: u32,
    /// The BLAKE3 hash of the body, 32 bytes.
    pub digest: Vec<u8>,
    /// The locket's key's signature of the serial, the systems, the format and the digest.
    pub signature: Vec<u8>,
}

/// A host's system, as an [`Envelope`] names it: its store path, and the derivation that builds
/// it.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize, Schema)]
#[cfg_attr(any(test, feature = "test-utils"), derive(proptest_derive::Arbitrary))]
pub struct System {
    /// The store path of the system.
    pub path: nix::StorePath,
    /// The store path of the derivation that builds it.
    pub derivation: nix::StorePath,
}

/// The prefix of every message that the locket's key signs for an envelope, so that a signature
/// of an envelope cannot be valid for any other message.
const ENVELOPE: &[u8] = b"locket envelope 1";

/// Why [`Envelope::open`] returned no declaration.
#[derive(Debug, thiserror::Error)]
pub enum Unopened {
    /// The locket's key did not sign the envelope.
    #[error("envelope not signed by the locket's key")]
    Signature(#[source] identity::Error),
    /// The body is not the one the envelope names.
    #[error("body does not match the envelope's digest")]
    Digest,
    /// The body is of a format this version does not read.
    #[error("unsupported declaration format {0}")]
    Format(u32),
    /// The body is not a declaration.
    #[error("body is not a declaration")]
    Decode(#[source] postcard::Error),
    /// The declaration's serial or systems differ from its envelope's.
    #[error("declaration does not match its envelope")]
    Mismatch,
}

/// A declaration as the locket's key signs it: its envelope, and its body. A kernel stores each
/// as the postcard encoding of the two, and [`Declare`](crate::kernel::Declare) hands one to a
/// kernel.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Signed {
    /// The envelope, which the locket's key signs.
    pub envelope: Envelope,
    /// The body, the declaration's encoding in the envelope's format.
    pub body: Vec<u8>,
}

impl Signed {
    /// Returns the declaration, if the locket whose id is `locket` signed it and this version
    /// reads its format ([`Envelope::open`]).
    ///
    /// # Errors
    ///
    /// Returns the reason [`Envelope::open`] gives.
    pub fn open(&self, locket: &Id<Locket>) -> Result<Declaration, Unopened> {
        self.envelope.open(&self.body, locket)
    }
}

impl From<(Envelope, Vec<u8>)> for Signed {
    fn from((envelope, body): (Envelope, Vec<u8>)) -> Signed {
        Signed { envelope, body }
    }
}

impl From<Signed> for (Envelope, Vec<u8>) {
    fn from(signed: Signed) -> (Envelope, Vec<u8>) {
        (signed.envelope, signed.body)
    }
}

impl From<Signed> for crate::kernel::Declare {
    fn from(signed: Signed) -> crate::kernel::Declare {
        crate::kernel::Declare {
            envelope: signed.envelope,
            body: signed.body,
        }
    }
}

impl From<crate::kernel::Declare> for Signed {
    fn from(declare: crate::kernel::Declare) -> Signed {
        Signed {
            envelope: declare.envelope,
            body: declare.body,
        }
    }
}

impl Envelope {
    /// Returns `declaration` signed by the locket seed `locket`: its envelope, and its body, the
    /// declaration's encoding.
    #[must_use]
    pub fn seal(declaration: &Declaration, locket: &Seed<Locket>) -> Signed {
        let body = crate::encode(declaration);
        let systems = declaration.systems();
        let envelope = Envelope::sign(declaration.serial, systems, FORMAT, &body, locket);
        Signed { envelope, body }
    }

    /// Returns the envelope of the declaration of `serial` that names `systems`, whose body
    /// `body` is of `format`, signed by the locket seed `locket`.
    #[must_use]
    pub fn sign(
        serial: u64,
        systems: BTreeMap<Name, System>,
        format: u32,
        body: &[u8],
        locket: &Seed<Locket>,
    ) -> Envelope {
        let mut envelope = Envelope {
            serial,
            systems,
            format,
            digest: Hash::of(body).0.to_vec(),
            signature: Vec::new(),
        };
        envelope.signature = locket.sign(&envelope.message()).to_bytes().to_vec();
        envelope
    }

    /// Returns the message that the locket's key signs: [`ENVELOPE`], then the postcard encoding
    /// of the serial, the systems, the format and the digest.
    fn message(&self) -> Vec<u8> {
        let signed = (self.serial, &self.systems, self.format, &self.digest);
        [ENVELOPE, &crate::encode(&signed)].concat()
    }

    /// Checks that the locket whose id is `locket` signed the envelope.
    ///
    /// # Errors
    ///
    /// Returns [`identity::Error::Signature`] if it did not.
    pub fn verify(&self, locket: &Id<Locket>) -> Result<(), identity::Error> {
        let signature = <[u8; 64]>::try_from(self.signature.as_slice())
            .map_err(|_| identity::Error::Signature)?;
        locket.verify(&self.message(), &Signature::from_bytes(&signature))
    }

    /// Returns the declaration that `body` contains, if the locket whose id is `locket` signed
    /// the envelope, `body` is the body it names, and its format is [`FORMAT`].
    ///
    /// # Errors
    ///
    /// Returns, in the order checked, [`Unopened::Signature`], [`Unopened::Digest`],
    /// [`Unopened::Format`] for a body of another format, [`Unopened::Decode`], and
    /// [`Unopened::Mismatch`].
    pub fn open(&self, body: &[u8], locket: &Id<Locket>) -> Result<Declaration, Unopened> {
        self.verify(locket).map_err(Unopened::Signature)?;
        if Hash::of(body).0[..] != self.digest[..] {
            return Err(Unopened::Digest);
        }
        if self.format != FORMAT {
            return Err(Unopened::Format(self.format));
        }
        let declaration: Declaration = crate::decode(body).map_err(Unopened::Decode)?;
        if declaration.serial != self.serial || declaration.systems() != self.systems {
            return Err(Unopened::Mismatch);
        }
        Ok(declaration)
    }
}

impl Event for Envelope {
    const TOPIC: TopicName = TopicName::from_static("locket.declaration.v8");
    type Key = ();

    fn key(&self) {}

    /// Returns `false`: only the operator, the command, publishes a declaration.
    fn writes(_: &Declaration, _: &Name, (): &()) -> bool {
        false
    }
}

/// The configuration of the whole system: hosts, components, topics, and, through the
/// components' worlds, the routes.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Schema)]
pub struct Declaration {
    /// The locket's name.
    pub locket: Name,
    /// The serial of the declaration it replaces, plus one.
    pub serial: u64,
    /// Each host, by name.
    pub hosts: BTreeMap<Name, Host>,
    /// The host with the role `database`, the database's primary: it appends every event.
    pub database: Name,
    /// The hosts with the role `replica`, the database's followers: each stores every event and
    /// body of the primary, and can be declared the primary in its place.
    pub replicas: Vec<Name>,
    /// The bucket in which the database keeps bodies, or `None` to keep them on the disk of each
    /// host with the role `database` or `replica`.
    pub bucket: Option<Bucket>,
    /// The builders, in the order listed in the locket's file. The first builder of a platform
    /// realises each derivation for that platform ([`Declaration::builds`]).
    pub builders: Vec<Builder>,
    /// The public key with which the command signs each store object it adds to a builder's
    /// store through `locket:nix/copy`, which accepts no other: the key that `kernel`, the
    /// command, derives at the operator's site for
    /// [`Purpose::NixCache`](identity::Purpose::NixCache), named `<locket>-operator`.
    pub operator_key: nix::narinfo::CacheKey,
    /// The edges, in order: the hosts with the role `edge`, which the locket's hostnames point to
    /// and on which `edge` listens on the public ports ([`edge::Table`](crate::edge::Table)). The
    /// first one orders the certificates ([`edge::orderer`](crate::edge::orderer)).
    pub edges: Vec<Name>,
    /// Each component, by name.
    pub components: BTreeMap<Name, Component>,
    /// Each topic, with its retention.
    pub topics: BTreeMap<TopicName, Retention>,
}

/// A host with the role `builder`, the platforms it builds, and the key that signs what it
/// serves.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Schema)]
pub struct Builder {
    /// The host.
    pub host: Name,
    /// The platforms it builds: its own, or another whose builds nix's remote builders perform
    /// for it, as a Mac's `nix.linux-builder` does.
    pub platforms: BTreeSet<Platform>,
    /// The public key of its binary cache, which signs each narinfo it serves through
    /// `locket:nix/cache`: the key that the component exporting it derives for
    /// [`Purpose::NixCache`](identity::Purpose::NixCache), named `<locket>-<host>`.
    pub key: nix::narinfo::CacheKey,
}

impl fmt::Display for Builder {
    /// Writes the host and the platforms it builds: `laptop (aarch64-darwin aarch64-linux)`.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let platforms: Vec<&str> = self
            .platforms
            .iter()
            .map(|platform| platform.as_str())
            .collect();
        write!(f, "{} ({})", self.host, platforms.join(" "))
    }
}

/// A machine.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Schema)]
pub struct Host {
    /// The host's identity on the wire: the public half of its endpoint key, derived from the
    /// root key.
    pub id: Id<identity::Host>,
    /// The platform that the host runs on.
    pub platform: Platform,
    /// The system that the host's modules evaluate to, which `nixos` or `nix-darwin` fetches and
    /// switches the host to. `None` for a host that runs its image unchanged.
    pub system: Option<Built>,
    /// The provider that creates the machine, or `None` for an existing machine.
    pub machine: Option<Machine>,
    /// The hostnames that the host's modules serve, as `locket.serve` configures them for its
    /// system: each public port of each hostname, on which the edges serve it, with where on this
    /// host and how the edge forwards it.
    pub serve: BTreeMap<Hostname, BTreeMap<u16, Forward>>,
    /// The units of the host's software that reach the internet through the edge's proxy, as
    /// `locket.egress` configures them for its system: each unit, by its name, with the
    /// destinations it may reach.
    pub egress: BTreeMap<Name, BTreeSet<Destination>>,
}

/// How the edge forwards a public port of a hostname to a port of the host that serves it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Schema)]
pub struct Forward {
    /// The port on the host's loopback address that the connection is forwarded to.
    pub port: u16,
    /// Where TLS ends.
    pub tls: Tls,
    /// Whether the connection begins with a PROXY protocol version 2 header that carries the
    /// client's address.
    pub proxy: bool,
}

/// Where the TLS of a forwarded connection ends.
#[derive(
    Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize, Schema,
)]
#[serde(rename_all = "lowercase")]
pub enum Tls {
    /// At the edge, which forwards the plaintext.
    Terminate,
    /// At the host's software: the edge routes by the ClientHello's server name and forwards the
    /// bytes it received.
    Passthrough,
    /// At the host's software, which starts TLS within its own protocol, such as SMTP's
    /// `STARTTLS`: the edge reads nothing and forwards the bytes it received.
    Raw,
}

impl fmt::Display for Tls {
    /// Writes the mode as `locket.serve` names it: `terminate`, `passthrough` or `raw`.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Tls::Terminate => "terminate",
            Tls::Passthrough => "passthrough",
            Tls::Raw => "raw",
        })
    }
}

impl FromStr for Tls {
    type Err = ParseError;

    /// Parses a mode in the form written by [`Display`](fmt::Display).
    ///
    /// # Errors
    ///
    /// Returns [`ParseError`] for any other word.
    fn from_str(text: &str) -> Result<Tls, ParseError> {
        match text {
            "terminate" => Ok(Tls::Terminate),
            "passthrough" => Ok(Tls::Passthrough),
            "raw" => Ok(Tls::Raw),
            _ => Err(ParseError::new(
                "tls: `terminate`, `passthrough` or `raw`",
                text,
            )),
        }
    }
}

/// A vendor's bucket in which the database keeps bodies, and how its instances access it: with a
/// token of each host's `database` for that host's audience, exchanged at the vendor, as returned
/// by its provider's `access`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Schema)]
pub struct Bucket {
    /// The bucket in the vendor's URL scheme, such as `gs://acme-home-bodies`.
    pub url: String,
    /// The audience of the tokens of each host's `database`, by host, which the vendor's token
    /// exchange accepts.
    pub audiences: BTreeMap<Name, String>,
}

impl Bucket {
    /// Returns the authorities at which `database` reaches the bucket, which its `http` grant
    /// lists: for a `gs://` bucket, Cloud Storage, and Google's Security Token Service, which
    /// exchanges a host's token for access to it. A bucket of any other scheme has none.
    #[must_use]
    pub fn authorities(&self) -> Vec<Authority> {
        if !self.url.starts_with("gs://") {
            return Vec::new();
        }
        ["storage.googleapis.com", "sts.googleapis.com"]
            .map(Authority::from_static)
            .into()
    }
}

/// A store path and the derivation that builds it: a host's system, or an app.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize, Schema)]
pub struct Built {
    /// The store path.
    pub path: nix::StorePath,
    /// The derivation that builds the store path.
    pub derivation: nix::Derivation,
}

/// The platform of a host, as `locket:infrastructure/types` defines it.
pub use crate::provider::types::Platform;

impl Platform {
    /// Returns the nix name of the platform.
    pub const fn as_str(self) -> &'static str {
        match self {
            Platform::Aarch64Linux => "aarch64-linux",
            Platform::X8664Linux => "x86_64-linux",
            Platform::Aarch64Darwin => "aarch64-darwin",
        }
    }
}

impl fmt::Display for Platform {
    /// Writes the nix name of the platform, such as `aarch64-linux`.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl FromStr for Platform {
    type Err = ParseError;

    /// Parses the nix name of a platform.
    ///
    /// # Errors
    ///
    /// Returns [`ParseError`] if the name is not the name of a platform.
    fn from_str(text: &str) -> Result<Platform, ParseError> {
        [
            Platform::Aarch64Linux,
            Platform::X8664Linux,
            Platform::Aarch64Darwin,
        ]
        .into_iter()
        .find(|platform| platform.as_str() == text)
        .ok_or_else(|| {
            ParseError::new(
                "platform: `aarch64-linux`, `x86_64-linux` or `aarch64-darwin`",
                text,
            )
        })
    }
}

/// The provider that creates a host's machine: a component that exports
/// `locket:infrastructure/machine`, the account in which it creates the machine, and the settings it
/// creates the machine with.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Schema)]
pub struct Machine {
    /// The component, such as `google-cloud`.
    pub provider: Name,
    /// The account: a name of `accounts.<provider>`.
    pub account: String,
    /// The provider's settings for the machine, as JSON: the options of
    /// `hosts.<host>.machine.<provider>` but its `account`, which only the provider reads.
    pub settings: String,
}

/// What each instance of a component is created from. A kernel replaces a running instance only
/// when this changes.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Schema)]
pub struct Instance {
    /// The code that the component runs.
    pub source: Source,
    /// The interfaces that the component imports and exports.
    pub world: World,
    /// The component's settings, plain values that it reads through `wasi:config`.
    pub settings: BTreeMap<String, String>,
    /// What the component's imports may access.
    pub grants: Grants,
    /// The maximum memory of an instance, in bytes, or `None` for a native component, which uses
    /// the kernel's memory.
    pub memory: Option<u64>,
}

/// A component: what each of its instances is created from, where it runs, and what is
/// addressed to it. The kernel and the component read where it runs and what is addressed to it
/// from the newest declaration when they need it, so a change to them replaces no instance.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Schema)]
pub struct Component {
    /// What each instance of the component is created from.
    pub instance: Instance,
    /// The hosts that the component runs on, one instance on each.
    pub hosts: Vec<Name>,
    /// Whether the component also runs at the operator's site, in the kernel of the command:
    /// each native component, and each component of the release that the command runs.
    pub operator: bool,
    /// The hostnames that the component serves: `edge` sends each request for one to its
    /// `wasi:http/handler`.
    pub hostnames: Vec<Hostname>,
    /// The items sealed to the component, by name, which it opens through
    /// `locket:kernel/identity`.
    pub sealed: BTreeMap<String, Item>,
}

impl Component {
    /// Returns whether the component runs on `host`.
    pub fn runs_on(&self, host: &Name) -> bool {
        self.hosts.contains(host)
    }

    /// Returns whether the component runs at `site`: on the host, or at the operator's site.
    pub fn runs_at(&self, site: &Site) -> bool {
        match site {
            Site::Host(host) => self.runs_on(host),
            Site::Operator => self.operator,
        }
    }

    /// Returns the store path and derivation of the component's WebAssembly, if it is an app.
    pub fn built(&self) -> Option<&Built> {
        match &self.instance.source {
            Source::Store(built) => Some(built),
            Source::Native | Source::Release => None,
        }
    }
}

/// The name of a component's WebAssembly file in its directory: `<release>/<name>/` in the
/// release, or its store path.
pub const WASM: &str = "component.wasm";

/// The code that a component runs.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Schema)]
pub enum Source {
    /// Native code linked into the kernel, listed in [`native`](crate::native).
    Native,
    /// WebAssembly from the kernel's own release: `<release>/<name>/component.wasm`.
    Release,
    /// WebAssembly in the host's store: `<path>/component.wasm`, for an app.
    Store(Built),
}

/// A component's world: the interfaces it imports and exports, each as named in WIT with its
/// version, such as `wasi:http/handler@0.3.2` or `locket:database/database@2.0.0`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, Schema)]
pub struct World {
    /// The imported interfaces.
    pub imports: Vec<Interface>,
    /// The exported interfaces.
    pub exports: Vec<Interface>,
}

impl World {
    /// Returns whether the world exports an interface that serves an import of `interface`
    /// ([`Interface::serves`]).
    #[must_use]
    pub fn exports(&self, interface: &Interface) -> bool {
        (self.exports.iter()).any(|export| export.serves(interface))
    }
}

/// An item sealed to a component: for each host it is for, keyed by the host's name, the
/// encoding of `identity::Sealed` under the host's seed, with the component's name and the item's
/// name as the two parts of associated data. The component opens it on each of those hosts
/// through `locket:kernel/identity`; on any other host it has no item of that name.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, Schema)]
pub struct Item(pub BTreeMap<Name, Vec<u8>>);

impl Item {
    /// Returns `value`, the item `item` of the component `component`, sealed to the host whose
    /// seed is `host`: the bytes that an [`Item`] contains for the host.
    ///
    /// # Examples
    ///
    /// ```
    /// use schema::declaration::Item;
    /// use schema::identity::{Root, Seed};
    ///
    /// let host = Seed::<Root>::generate().child(&"dev".parse()?).child(&"dev-3".parse()?);
    /// let nixos = "nixos".parse()?;
    /// let sealed = Item::seal(&host, &nixos, "token", b"re_123");
    /// assert_eq!(*Item::open(&host, &nixos, "token", &sealed)?, b"re_123");
    /// # Ok::<(), schema::identity::Error>(())
    /// ```
    #[must_use]
    pub fn seal(
        host: &Seed<identity::Host>,
        component: &Name,
        item: &str,
        value: &[u8],
    ) -> Vec<u8> {
        host.seal(&associated(component, item), value).encode()
    }

    /// Returns the value that [`Item::seal`] sealed to the host whose seed is `host`, as the item
    /// `item` of the component `component`. It is zeroized when dropped.
    ///
    /// # Errors
    ///
    /// Returns [`identity::Error::Decode`] if `sealed` is not a sealed value, and
    /// [`identity::Error::Open`] if it does not open under `host`, `component` and `item`.
    pub fn open(
        host: &Seed<identity::Host>,
        component: &Name,
        item: &str,
        sealed: &[u8],
    ) -> identity::Result<Zeroizing<Vec<u8>>> {
        let sealed = Sealed::decode(sealed)?;
        host.open(&associated(component, item), &sealed)
    }
}

/// Returns the associated data under which an item is sealed: the component's name, then the
/// item's name, each as a separate part.
fn associated<'a>(component: &'a Name, item: &'a str) -> [&'a [u8]; 2] {
    [component.as_bytes(), item.as_bytes()]
}

/// What a component may reach outside itself. An import without a grant reaches nothing.
///
/// Two grants are escapes, which no app may have: `unsafe`, the host, and `sockets`, the host's
/// network. The others are scoped. `component.toml` configures it as the table `grants`, with
/// each mode as a word. The default grants allow no access.
#[serde_as]
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Grants {
    /// The host: `locket:kernel/proc`, which runs any program as the kernel's user, and
    /// `wasi:filesystem` of the host's whole filesystem at `/`, read and write.
    pub r#unsafe: bool,
    /// `wasi:sockets`: listening on any port and connecting to any address. Only `edge` has it.
    pub sockets: bool,
    /// `wasi:filesystem`: a private directory of the component at `/state`, which its host
    /// persists.
    pub state: bool,
    /// `wasi:http/client`: the authorities that the component sends requests to, each over
    /// `https`, at the specified port or at 443 if none is specified.
    #[serde_as(as = "Vec<DisplayFromStr>")]
    pub http: Vec<Authority>,
    /// `locket:database`: the topics that the component reads or writes. Reading an event grants
    /// reading its body.
    #[serde_as(as = "BTreeMap<_, IfIsHumanReadable<DisplayFromStr>>")]
    pub topics: BTreeMap<TopicName, Mode>,
}

impl Schema for Grants {
    /// The schema that the derive would generate, with each authority of `http` as its text.
    const SCHEMA: &'static NamedType = &NamedType {
        name: "Grants",
        ty: &DataModelType::Struct(&[
            &NamedValue {
                name: "unsafe",
                ty: bool::SCHEMA,
            },
            &NamedValue {
                name: "sockets",
                ty: bool::SCHEMA,
            },
            &NamedValue {
                name: "state",
                ty: bool::SCHEMA,
            },
            &NamedValue {
                name: "http",
                ty: <Vec<String>>::SCHEMA,
            },
            &NamedValue {
                name: "topics",
                ty: <BTreeMap<TopicName, Mode>>::SCHEMA,
            },
        ]),
    };
}

impl Grants {
    /// Returns whether the grants allow the component to access `topic` with mode `how`. A read
    /// grant allows reading, and a write grant allows reading and writing.
    pub fn uses(&self, topic: &TopicName, how: Mode) -> bool {
        (self.topics.get(topic)).is_some_and(|granted| {
            matches!((granted, how), (Mode::Write, _) | (Mode::Read, Mode::Read))
        })
    }
}

/// The access mode of a component to a topic.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Schema)]
pub enum Mode {
    /// Read access.
    Read,
    /// Read and write access.
    Write,
}

impl fmt::Display for Mode {
    /// Writes the mode as a verb, `read` or `write`.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Mode::Read => "read",
            Mode::Write => "write",
        })
    }
}

impl FromStr for Mode {
    type Err = ParseError;

    /// Parses a mode in the form written by [`Display`](fmt::Display).
    ///
    /// # Errors
    ///
    /// Returns [`ParseError`] for any other word.
    fn from_str(text: &str) -> Result<Mode, ParseError> {
        match text {
            "read" => Ok(Mode::Read),
            "write" => Ok(Mode::Write),
            _ => Err(ParseError::new("mode: `read` or `write`", text)),
        }
    }
}

impl Declaration {
    /// Returns the system of each host that has one, as its [`Envelope`] names it.
    pub fn systems(&self) -> BTreeMap<Name, System> {
        let systems = self.hosts.iter().filter_map(|(name, host)| {
            let built = host.system.as_ref()?;
            let system = System {
                path: built.path.clone(),
                derivation: built.derivation.path.clone(),
            };
            Some((name.clone(), system))
        });
        systems.collect()
    }

    /// Returns whether this declaration supersedes the declaration with serial `stored`, or no
    /// declaration if `stored` is `None`, that is, whether a host that has stored that declaration
    /// applies this one. A declaration supersedes only a declaration with a lower serial.
    pub fn supersedes(&self, stored: Option<u64>) -> bool {
        stored.is_none_or(|stored| self.serial > stored)
    }

    /// Returns the host that serves a request for `component` sent from the host `from`, or from
    /// the operator's site if `from` is `None`: `from` if the component runs there, otherwise the
    /// component's first host that makes the platform of `from` ([`Declaration::makes`]),
    /// otherwise its first host.
    ///
    /// Returns `None` for a component that no host runs.
    pub fn host<'a>(&'a self, component: &Name, from: Option<&'a Name>) -> Option<&'a Name> {
        let component = self.components.get(component)?;
        if let Some(from) = from
            && component.runs_on(from)
        {
            return Some(from);
        }
        let platform = from
            .and_then(|from| self.hosts.get(from))
            .map(|host| host.platform);
        let making = (component.hosts.iter())
            .find(|host| platform.is_some_and(|platform| self.makes(host, platform)));
        making.or(component.hosts.first())
    }

    /// Returns whether `host` makes `platform`: a builder makes each platform it builds, and any
    /// other host its own platform.
    pub fn makes(&self, host: &Name, platform: Platform) -> bool {
        match self.builders.iter().find(|builder| builder.host == *host) {
            Some(builder) => builder.platforms.contains(&platform),
            None => self
                .hosts
                .get(host)
                .is_some_and(|host| host.platform == platform),
        }
    }

    /// Returns the builder of `platform`: the first builder that builds it.
    pub fn builder(&self, platform: Platform) -> Option<&Builder> {
        (self.builders.iter()).find(|builder| builder.platforms.contains(&platform))
    }

    /// Returns the store paths that `host` needs in its store: its system and each app assigned
    /// to it.
    pub fn holds<'a>(&'a self, host: &Name) -> impl Iterator<Item = &'a Built> {
        let system = self.hosts.get(host).and_then(|host| host.system.as_ref());
        let apps = self
            .components
            .values()
            .filter(move |component| component.runs_on(host))
            .filter_map(Component::built);
        system.into_iter().chain(apps)
    }

    /// Returns the store paths that the builder `host` builds: each [`Built`] in the declaration
    /// whose derivation builds on a platform of which `host` is the builder
    /// ([`Declaration::builder`]).
    pub fn builds<'a>(&'a self, host: &Name) -> impl Iterator<Item = &'a Built> {
        let builds = move |built: &&Built| {
            (self.builder(built.derivation.platform)).is_some_and(|builder| builder.host == *host)
        };
        let systems = self.hosts.values().filter_map(|host| host.system.as_ref());
        let apps = self.components.values().filter_map(Component::built);
        let mut seen = BTreeSet::new();
        systems
            .chain(apps)
            .filter(builds)
            .filter(move |built| seen.insert(&built.path))
    }

    /// Returns whether the declaration assigns the component of `placement` to its site.
    pub fn places(&self, placement: &Placement) -> bool {
        self.components
            .get(&placement.component)
            .is_some_and(|component| component.runs_at(&placement.site))
    }

    /// Returns whether `principal` may send a request for `interface` to the component `target`.
    ///
    /// The operator, the command, may send any request. A component may send it if the
    /// declaration assigns the component to its site, its world imports `interface`, and
    /// `target` exports it, that is, if a route binds its import to `target`. An interface that
    /// `target` also imports at any version, such as `locket:database/peer`, is one between the
    /// instances of `target`: only `target` itself may send it.
    pub fn admits(&self, principal: &Principal, target: &Name, interface: &Interface) -> bool {
        match principal {
            Principal::Operator => true,
            Principal::Component(placement) => {
                let peers = |target: &Component| {
                    let mut imports = target.instance.world.imports.iter();
                    imports.any(|import| import.eq_ignore_version(interface))
                };
                self.places(placement)
                    && routes(&self.components, &placement.component, interface).contains(&target)
                    && (placement.component == *target
                        || !self.components.get(target).is_some_and(peers))
            }
        }
    }

    /// Returns whether the component at `placement` is assigned to its site and has a grant to
    /// access `topic` with mode `how`.
    pub fn uses(&self, placement: &Placement, topic: &TopicName, how: Mode) -> bool {
        self.places(placement)
            && self
                .components
                .get(&placement.component)
                .is_some_and(|component| component.instance.grants.uses(topic, how))
    }

    /// Returns whether `principal` may access `topic` with mode `how`: the operator may access
    /// every topic, and a component as determined by [`Declaration::uses`].
    pub fn grants(&self, principal: &Principal, topic: &TopicName, how: Mode) -> bool {
        match principal {
            Principal::Operator => true,
            Principal::Component(placement) => self.uses(placement, topic, how),
        }
    }

    /// Returns whether `principal` may append `put` to `topic`, given that it has a grant for the
    /// topic. For one of locket's own topics, a put's value must be the topic's event and its key
    /// the event's key, and a removal has no value; the operator may write any key, a component
    /// on a host only a key that its host may write under the rule of the topic's event
    /// ([`Event::writes`]), and a component at the operator's site none. A put to any other
    /// topic is allowed.
    pub fn writes<B>(&self, principal: &Principal, topic: &TopicName, put: &Put<B>) -> bool {
        writes(self, principal, topic, put)
    }
}

/// The retention period, in seconds, of a topic with a periodic retention: thirty days.
const PERIOD: u64 = 30 * 24 * 60 * 60;

/// The lifetime, in seconds, of a certificate issued by an ACME CA: ninety days.
/// `locket.certificate.v4` keeps an event for this long.
const LIFETIME: u64 = 90 * 24 * 60 * 60;

/// Returns whether the declaration allows a put of the key and the value, or the removal of the
/// key if there is no value, by a component on the host, or by the operator if there is no host.
/// A value must be the postcard encoding of the topic's event, and the key must be that event's
/// key, or none for an event without one. A component's key must parse as the event's key and be
/// allowed by [`Event::writes`]; the operator may write any key.
type Writes = fn(&Declaration, Option<&Name>, Option<&str>, Option<&[u8]>) -> bool;

/// One of locket's own topics: its retention, and who may write each key.
struct Own {
    topic: TopicName,
    retention: Retention,
    writes: Writes,
}

impl Own {
    /// Returns the topic of `E`, with `retention` and keys of type `E::Key`.
    fn keyed<E: Event>(retention: Retention) -> Own
    where
        E::Key: FromStr + fmt::Display,
    {
        Own {
            topic: E::TOPIC,
            retention,
            writes: |declaration, host, key, value| {
                let Some(key) = key else {
                    return false;
                };
                let valued = |value| {
                    crate::decode::<E>(value).is_ok_and(|event| event.key().to_string() == key)
                };
                value.is_none_or(valued)
                    && host.is_none_or(|host| {
                        (key.parse()).is_ok_and(|key| E::writes(declaration, host, &key))
                    })
            },
        }
    }

    /// Returns the topic of `E`, whose events have no key.
    fn keyless<E: Event<Key = ()>>(retention: Retention) -> Own {
        Own {
            topic: E::TOPIC,
            retention,
            writes: |declaration, host, key, value| {
                key.is_none()
                    && value.is_none_or(|value| crate::decode::<E>(value).is_ok())
                    && host.is_none_or(|host| E::writes(declaration, host, &()))
            },
        }
    }
}

/// Returns each of locket's own topics. A switch is kept forever, because a host records none after
/// the one that ended for the newest declaration, however long that declaration runs.
fn own() -> [Own; 6] {
    [
        Own::keyless::<Envelope>(Retention::Forever),
        Own::keyed::<nix::Build>(Retention::Period(PERIOD)),
        Own::keyed::<nix::Switch>(Retention::Forever),
        Own::keyed::<crate::kernel::Status>(Retention::Compact),
        Own::keyless::<crate::kernel::Diagnostic>(Retention::Period(PERIOD)),
        Own::keyed::<crate::certificate::Certificate>(Retention::Period(LIFETIME)),
    ]
}

/// Returns each of locket's own topics with its retention.
pub fn retention() -> [(TopicName, Retention); 6] {
    own().map(|own| (own.topic, own.retention))
}

/// Returns whether `declaration` allows `put` to `topic` by `principal`. For one of locket's own topics, the
/// topic's [`Own::writes`] decides for the operator and for a component on a host, by its host;
/// a component at the operator's site has no host, so it writes none of their keys. A put to any
/// other topic is allowed.
fn writes<B>(
    declaration: &Declaration,
    principal: &Principal,
    topic: &TopicName,
    put: &Put<B>,
) -> bool {
    let mut own = own().into_iter();
    let Some(own) = own.find(|own| own.topic == *topic) else {
        return true;
    };
    let host = match principal {
        Principal::Operator => None,
        Principal::Component(placement) => match &placement.site {
            Site::Host(host) => Some(host),
            Site::Operator => return false,
        },
    };
    (own.writes)(declaration, host, put.key.as_deref(), put.value.as_deref())
}

/// Why a host has not exactly one component that exports an interface ([`exporter`]).
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum Unexported {
    /// No component of the host exports the interface.
    #[error("no component of `{host}` exports `{interface}`")]
    Absent {
        /// The host.
        host: Name,
        /// The interface.
        interface: Interface,
    },
    /// Several components of the host export the interface, so a request for it cannot tell
    /// which one is meant, and is sent to none.
    #[error("several components of `{host}` export `{interface}`: {}", .exporters.join(", "))]
    Several {
        /// The host.
        host: Name,
        /// The interface.
        interface: Interface,
        /// The components that export it, by name.
        exporters: Vec<Name>,
    },
}

/// Returns the one component of `components` that runs on `host` and exports `interface`.
///
/// # Errors
///
/// Returns [`Unexported::Absent`] if no component of `host` exports `interface`, and
/// [`Unexported::Several`] if several do.
pub fn exporter<'a>(
    components: &'a BTreeMap<Name, Component>,
    host: &Name,
    interface: &Interface,
) -> Result<&'a Name, Unexported> {
    let exports = |component: &Component| {
        component.runs_on(host) && component.instance.world.exports(interface)
    };
    let exporters: Vec<&Name> = (components.iter())
        .filter_map(|(name, component)| exports(component).then_some(name))
        .collect();
    match exporters[..] {
        [exporter] => Ok(exporter),
        [] => Err(Unexported::Absent {
            host: host.clone(),
            interface: interface.clone(),
        }),
        _ => Err(Unexported::Several {
            host: host.clone(),
            interface: interface.clone(),
            exporters: exporters.into_iter().cloned().collect(),
        }),
    }
}

/// Returns the components of `components` whose world exports `interface`.
fn exporters<'a>(
    components: &'a BTreeMap<Name, Component>,
    interface: &Interface,
) -> Vec<&'a Name> {
    components
        .iter()
        .filter(|(_, component)| component.instance.world.exports(interface))
        .map(|(name, _)| name)
        .collect()
}

/// Returns the components of `components` to which a route may bind the import of `interface`
/// by `component`: the components that export it, if `component`'s world imports it.
fn routes<'a>(
    components: &'a BTreeMap<Name, Component>,
    component: &Name,
    interface: &Interface,
) -> Vec<&'a Name> {
    let imports = |component: &Component| component.instance.world.imports.contains(interface);
    if components.get(component).is_some_and(imports) {
        exporters(components, interface)
    } else {
        Vec::new()
    }
}

/// Returns the single component of `components` that serves `interface` to `component`, whose
/// world imports it.
///
/// Returns `None` if the world does not import it, or if no component or several components
/// export it. Among several exporters, a request's name, an event's topic or a provider's resource
/// chooses.
pub fn route<'a>(
    components: &'a BTreeMap<Name, Component>,
    component: &Name,
    interface: &Interface,
) -> Option<&'a Name> {
    match routes(components, component, interface)[..] {
        [exporter] => Some(exporter),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use std::assert_matches;

    use expect_test::expect;
    use proptest::prelude::*;

    use super::*;
    use crate::certificate::Certificate;
    use crate::interface::{self, http::HANDLER as HTTP_HANDLER};
    use crate::kernel::{Diagnostic, Status};
    use crate::native::{DATABASE, KERNEL};
    use crate::nix::{Build, Switch};
    use crate::test::{CLOUD, GUEST, LAPTOP, LOCKET, SITE, built};

    fn name(text: &str) -> Name {
        text.parse().expect("a name")
    }

    /// Returns the seed of the locket `home` under the root seed of the simulation with `seed`.
    fn locket(seed: u8) -> Seed<Locket> {
        crate::test::root(seed.into()).child(&name("home"))
    }

    #[test]
    fn the_grants_schema_names_each_field_of_the_grants() {
        let Grants {
            r#unsafe: _,
            sockets: _,
            state: _,
            http: _,
            topics: _,
        } = Grants::default();
        let DataModelType::Struct(fields) = Grants::SCHEMA.ty else {
            panic!("the grants are a struct");
        };
        let names: Vec<&str> = fields.iter().map(|field| field.name).collect();
        let expected = ["unsafe", "sockets", "state", "http", "topics"];
        assert_eq!(names, expected);
    }

    /// The component that sends requests through `wasi:http/handler`, on `cloud` and `guest`.
    const PROXY: Name = Name::from_static("edge");

    /// Returns the canonical declaration with [`PROXY`].
    fn declaration() -> Declaration {
        let mut declaration = crate::test::declaration();
        let site = declaration.components[&SITE].clone();
        let proxy = Component {
            instance: Instance {
                source: Source::Release,
                world: World {
                    imports: vec![HTTP_HANDLER],
                    exports: Vec::new(),
                },
                ..site.instance.clone()
            },
            hosts: vec![CLOUD, GUEST],
            hostnames: Vec::new(),
            ..site
        };
        declaration.components.insert(PROXY, proxy);
        declaration
    }

    /// Returns the seed of the canonical locket.
    fn canonical() -> Seed<Locket> {
        crate::test::root(0).child(&LOCKET)
    }

    #[test]
    fn a_declaration_opens_only_under_the_lockets_id() {
        let Signed { envelope, body } = Envelope::seal(&declaration(), &canonical());
        let opened = envelope.open(&body, &canonical().id());
        assert_eq!(opened.expect("the locket signed it"), declaration());
        let other = crate::test::root(1).child(&LOCKET).id();
        assert_matches!(
            envelope.open(&body, &other),
            Err(Unopened::Signature(identity::Error::Signature))
        );
    }

    #[test]
    fn an_envelope_names_each_hosts_system_and_its_body() {
        let Signed { envelope, body } = Envelope::seal(&declaration(), &canonical());
        let systems = declaration().hosts.into_iter().map(|(name, host)| {
            let built = host.system.expect("each canonical host has a system");
            let system = System {
                path: built.path,
                derivation: built.derivation.path,
            };
            (name, system)
        });
        assert_eq!(envelope.systems, systems.collect::<BTreeMap<_, _>>());
        assert_eq!(envelope.serial, declaration().serial);
        assert_eq!(envelope.digest, Hash::of(&body).0);
        assert_eq!(envelope.format, FORMAT);
    }

    #[test]
    fn a_body_of_another_format_is_verified_and_not_read() {
        let locket = canonical();
        let body = crate::encode(&declaration());
        let systems = declaration().systems();
        let envelope = Envelope::sign(1, systems, FORMAT + 1, &body, &locket);
        assert_eq!(envelope.verify(&locket.id()).ok(), Some(()));
        let opened = envelope.open(&body, &locket.id());
        assert_matches!(opened, Err(Unopened::Format(format)) if format == FORMAT + 1);
        let shown = opened.expect_err("another format").to_string();
        assert_eq!(
            shown,
            format!("unsupported declaration format {}", FORMAT + 1)
        );
    }

    #[test]
    fn a_body_the_envelope_does_not_name_does_not_open() {
        let Signed { envelope, .. } = Envelope::seal(&declaration(), &canonical());
        let other = Declaration {
            serial: 2,
            ..declaration()
        };
        let body = crate::encode(&other);
        let opened = envelope.open(&body, &canonical().id());
        assert_matches!(opened, Err(Unopened::Digest));
    }

    #[test]
    fn a_declaration_unlike_its_envelope_does_not_open() {
        let locket = canonical();
        let body = crate::encode(&declaration());
        let envelope = Envelope::sign(2, declaration().systems(), FORMAT, &body, &locket);
        let opened = envelope.open(&body, &locket.id());
        assert_matches!(opened, Err(Unopened::Mismatch));
    }

    /// Returns `bytes` as hexadecimal digits, 32 bytes to a line.
    fn hex(bytes: &[u8]) -> String {
        let line =
            |line: &[u8]| -> String { line.iter().map(|byte| format!("{byte:02x}")).collect() };
        bytes.chunks(32).map(line).collect::<Vec<_>>().join("\n")
    }

    // The envelope's layout never changes: a kernel of any version reads these bytes.
    #[test]
    fn an_envelopes_bytes_never_change() {
        let path = |name: &str| -> nix::StorePath {
            format!("/nix/store/0c0xg1fp4f8wg2nfz3dnp5z7jd9ddx0m-{name}")
                .parse()
                .expect("a store path")
        };
        let system = System {
            path: path("system"),
            derivation: path("system.drv"),
        };
        let envelope = Envelope {
            serial: 300,
            systems: BTreeMap::from([(CLOUD, system)]),
            format: 1,
            digest: vec![0xab; 32],
            signature: vec![0xcd; 64],
        };
        expect![[r#"
            ac020105636c6f7564322f6e69782f73746f72652f3063307867316670346638
            7767326e667a33646e70357a376a6439646478306d2d73797374656d362f6e69
            782f73746f72652f30633078673166703466387767326e667a33646e70357a37
            6a6439646478306d2d73797374656d2e6472760120ababababababababababab
            ababababababababababababababababababababab40cdcdcdcdcdcdcdcdcdcd
            cdcdcdcdcdcdcdcdcdcdcdcdcdcdcdcdcdcdcdcdcdcdcdcdcdcdcdcdcdcdcdcd
            cdcdcdcdcdcdcdcdcdcdcdcdcdcdcdcdcdcdcdcdcdcd"#]]
        .assert_eq(&hex(&crate::encode(&envelope)));
        expect![[r#"
            6c6f636b657420656e76656c6f70652031ac020105636c6f7564322f6e69782f
            73746f72652f30633078673166703466387767326e667a33646e70357a376a64
            39646478306d2d73797374656d362f6e69782f73746f72652f30633078673166
            703466387767326e667a33646e70357a376a6439646478306d2d73797374656d
            2e6472760120abababababababababababababababababababababababababab
            abababababab"#]]
        .assert_eq(&hex(&envelope.message()));
    }

    #[test]
    fn a_declaration_supersedes_none_and_one_of_a_lower_serial_alone() {
        let declaration = Declaration {
            serial: 2,
            ..declaration()
        };
        let stored = [None, Some(1), Some(2), Some(3)];
        let superseded = stored.map(|stored| declaration.supersedes(stored));
        assert_eq!(superseded, [true, true, false, false]);
    }

    #[test]
    fn a_route_binds_an_import_to_its_one_exporter() {
        let mut declaration = declaration();
        let database = &interface::database::READ;
        let routed = |declaration: &Declaration, component: &Name| -> Option<Name> {
            route(&declaration.components, component, database).cloned()
        };
        assert_eq!(routed(&declaration, &KERNEL), Some(DATABASE));
        assert_eq!(routed(&declaration, &SITE), None);
        let exporter = declaration.components[&DATABASE].clone();
        declaration
            .components
            .insert(Name::from_static("another"), exporter);
        assert_eq!(routed(&declaration, &KERNEL), None);
    }

    #[test]
    fn a_hosts_exporter_of_an_interface_is_its_one_component_that_exports_it() {
        let shell = &interface::shell::SHELL;
        let mut declaration = declaration();
        let site = declaration
            .components
            .get_mut(&SITE)
            .expect("the app `site`");
        site.instance.world.exports.push(shell.clone());
        let components = &declaration.components;
        assert_matches!(exporter(components, &CLOUD, shell), Ok(name) if *name == SITE);
        assert_matches!(
            exporter(components, &LAPTOP, shell),
            Err(Unexported::Absent { host, .. }) if host == LAPTOP
        );
        let blog = Name::from_static("blog");
        let other = declaration.components[&SITE].clone();
        declaration.components.insert(blog.clone(), other);
        assert_matches!(
            exporter(&declaration.components, &CLOUD, shell),
            Err(Unexported::Several { host, exporters, .. })
                if host == CLOUD && exporters == [blog, SITE]
        );
    }

    #[test]
    fn a_route_binds_an_import_to_an_export_of_its_version_or_a_later_compatible_one() {
        let mut declaration = declaration();
        let imports = ["1.0.0", "1.2.0", "1.3.0", "2.0.0"].map(|at| {
            let import = format!("test:x/y@{at}");
            import.parse::<Interface>().expect("an interface")
        });
        let components = &mut declaration.components;
        let exporter = components.get_mut(&DATABASE).expect("the database");
        exporter.instance.world.exports = vec![Interface::from_static("test:x/y@1.2.0")];
        let importer = components.get_mut(&SITE).expect("the app");
        importer.instance.world.imports = imports.to_vec();
        let routed = imports
            .each_ref()
            .map(|import| route(&declaration.components, &SITE, import));
        let exporter = Some(&DATABASE);
        assert_eq!(routed, [exporter, exporter, None, None]);
    }

    #[test]
    fn a_component_is_admitted_by_its_import_at_its_site_to_a_component_that_exports_it() {
        let mut declaration = declaration();
        let database = &interface::database::READ;
        let at = |site: Name| {
            Principal::Component(Placement {
                component: SITE,
                site: Site::Host(site),
            })
        };
        assert!(
            !declaration.admits(&at(CLOUD), &DATABASE, database),
            "not imported"
        );
        let site = declaration.components.get_mut(&SITE).expect("the app");
        site.instance.world.imports.push(database.clone());
        assert!(declaration.admits(&at(CLOUD), &DATABASE, database));
        assert!(
            !declaration.admits(&at(LAPTOP), &DATABASE, database),
            "not placed there"
        );
        assert!(
            !declaration.admits(&at(CLOUD), &KERNEL, database),
            "not exported"
        );
    }

    #[test]
    fn an_interface_its_target_also_imports_is_admitted_from_the_target_alone() {
        let mut declaration = declaration();
        let peer = &interface::database::PEER;
        let site = declaration.components.get_mut(&SITE).expect("the app");
        site.instance.world.imports.push(peer.clone());
        let on_cloud = |component: Name| {
            Principal::Component(Placement {
                component,
                site: Site::Host(CLOUD),
            })
        };
        assert!(!declaration.admits(&on_cloud(SITE), &DATABASE, peer));
        assert!(declaration.admits(&on_cloud(DATABASE), &DATABASE, peer));
        let database = &interface::database::READ;
        assert!(declaration.admits(&on_cloud(KERNEL), &DATABASE, database));
    }

    #[test]
    fn an_interface_its_target_also_imports_is_admitted_from_the_target_alone_at_any_version() {
        let mut declaration = declaration();
        let earlier = &interface::database::PEER;
        let (name, at) = earlier
            .split_once('@')
            .expect("an interface with its version");
        let mut version = semver::Version::parse(at).expect("a version");
        version.patch += 1;
        let later = &format!("{name}@{version}").parse::<Interface>();
        let later = later.as_ref().expect("an interface");
        let target = declaration
            .components
            .get_mut(&DATABASE)
            .expect("the database");
        let world = &mut target.instance.world;
        for listed in [&mut world.imports, &mut world.exports] {
            listed.retain(|listed| listed != earlier);
            listed.push(later.clone());
        }
        let site = declaration.components.get_mut(&SITE).expect("the app");
        site.instance.world.imports.push(earlier.clone());
        let on_cloud = |component: Name| {
            Principal::Component(Placement {
                component,
                site: Site::Host(CLOUD),
            })
        };
        let routed = route(&declaration.components, &SITE, earlier);
        assert_eq!(routed, Some(&DATABASE));
        assert!(!declaration.admits(&on_cloud(SITE), &DATABASE, earlier));
        assert!(declaration.admits(&on_cloud(DATABASE), &DATABASE, later));
    }

    #[test]
    fn the_operator_is_admitted_everywhere() {
        let declaration = declaration();
        for (target, component) in &declaration.components {
            let world = &component.instance.world;
            for interface in world.imports.iter().chain(&world.exports) {
                assert!(declaration.admits(&Principal::Operator, target, interface));
            }
        }
        for topic in declaration.topics.keys() {
            for how in [Mode::Read, Mode::Write] {
                assert!(declaration.grants(&Principal::Operator, topic, how));
            }
        }
    }

    #[test]
    fn a_request_is_served_on_the_senders_host_first() {
        let mut declaration = declaration();
        let site = declaration.components.get_mut(&SITE).expect("the app");
        site.hosts = vec![LAPTOP, CLOUD];
        let elsewhere = Name::from_static("elsewhere");
        assert_eq!(declaration.host(&SITE, Some(&LAPTOP)), Some(&LAPTOP));
        assert_eq!(declaration.host(&SITE, Some(&GUEST)), Some(&CLOUD));
        assert_eq!(declaration.host(&SITE, Some(&elsewhere)), Some(&LAPTOP));
        assert_eq!(declaration.host(&SITE, None), Some(&LAPTOP));
        let unplaced = Name::from_static("unplaced");
        assert_eq!(declaration.host(&unplaced, Some(&GUEST)), None);
    }

    #[test]
    fn a_builder_builds_each_path_of_its_platform_once() {
        let mut declaration = declaration();
        let site = declaration.components[&SITE].clone();
        declaration
            .components
            .insert(Name::from_static("mirror"), site);
        let builds = |host: &Name| declaration.builds(host).cloned().collect::<Vec<_>>();
        let linux = |name: &str| built(name, Platform::Aarch64Linux);
        let systems = [
            linux("system-cloud-1"),
            linux("system-guest-1"),
            linux("site"),
        ];
        assert_eq!(builds(&GUEST), systems);
        assert_eq!(
            builds(&LAPTOP),
            [built("system-laptop-1", Platform::Aarch64Darwin)]
        );
        assert_eq!(builds(&CLOUD), Vec::new());
    }

    #[test]
    fn a_host_holds_its_system_and_its_apps() {
        let declaration = declaration();
        let holds: Vec<&Built> = declaration.holds(&CLOUD).collect();
        let linux = |name: &str| built(name, Platform::Aarch64Linux);
        assert_eq!(holds, [&linux("system-cloud-1"), &linux("site")]);
    }

    /// Returns the component `kernel` on `host`.
    fn kernel(host: &Name) -> Principal {
        Principal::Component(Placement {
            component: KERNEL,
            site: Site::Host(host.clone()),
        })
    }

    /// Returns the put of `value` as `key`, or the removal of `key` if `value` is `None`.
    fn put(key: Option<&str>, value: Option<Vec<u8>>) -> Put<()> {
        Put {
            key: key.map(str::to_owned),
            value,
            body: None,
            expected: None,
        }
    }

    #[test]
    fn a_hosts_status_and_switch_are_written_by_that_host_alone() {
        let declaration = crate::test::declaration();
        let switch = |host: &Name| Switch {
            host: host.clone(),
            serial: declaration.serial,
            system: None,
            stage: nix::Stage::Fetching,
        };
        for host in [CLOUD, GUEST, LAPTOP] {
            for key in [CLOUD, GUEST, LAPTOP] {
                let puts: [(TopicName, Put<()>); 4] = [
                    (
                        Status::TOPIC,
                        Put::set(&crate::test::status(&declaration, &key)),
                    ),
                    (Status::TOPIC, Put::delete::<Status>(&key)),
                    (Switch::TOPIC, Put::set(&switch(&key))),
                    (Switch::TOPIC, Put::delete::<Switch>(&key)),
                ];
                for (topic, put) in &puts {
                    let writes = declaration.writes(&kernel(&host), topic, put);
                    assert_eq!(writes, host == key, "{host}: `{key}` of `{topic}`");
                }
            }
        }
    }

    // A deploy of a declaration that has run for longer than a period reads how each host's switch
    // to it ended.
    #[test]
    fn a_hosts_last_switch_is_kept_however_long_ago_it_ended() {
        let mut topics = retention().into_iter();
        let switches = topics.find(|(topic, _)| *topic == Switch::TOPIC);
        assert_matches!(switches, Some((_, Retention::Forever)));
    }

    #[test]
    fn a_build_is_written_by_the_first_builder_of_its_platform_alone() {
        let mut declaration = crate::test::declaration();
        let linux = built("system-cloud-1", Platform::Aarch64Linux)
            .derivation
            .path;
        let darwin = built("system-laptop-1", Platform::Aarch64Darwin)
            .derivation
            .path;
        let elsewhere = built("elsewhere", Platform::Aarch64Linux).derivation.path;
        let writes = |declaration: &Declaration, host: &Name, key: &nix::StorePath| {
            let build = Build {
                derivation: key.clone(),
                serial: declaration.serial,
                stage: nix::BuildStage::Building,
            };
            declaration.writes(&kernel(host), &Build::TOPIC, &Put::<()>::set(&build))
        };
        for (host, key, written) in [
            (GUEST, &linux, true),
            (GUEST, &darwin, false),
            (GUEST, &elsewhere, false),
            (LAPTOP, &darwin, true),
            (LAPTOP, &linux, false),
            (CLOUD, &linux, false),
        ] {
            assert_eq!(writes(&declaration, &host, key), written, "{host}: `{key}`");
        }
        let cloud = Builder {
            host: CLOUD,
            platforms: BTreeSet::from([Platform::Aarch64Linux]),
            key: crate::test::cache_key(&CLOUD),
        };
        declaration.builders.insert(0, cloud);
        assert!(writes(&declaration, &CLOUD, &linux));
        assert!(!writes(&declaration, &GUEST, &linux));
    }

    #[test]
    fn a_key_that_does_not_parse_as_its_events_is_written_by_no_host() {
        let declaration = crate::test::declaration();
        for (topic, key) in [
            (Status::TOPIC, "not a name"),
            (Build::TOPIC, "cloud"),
            (Certificate::TOPIC, "Not a hostname"),
            (Diagnostic::TOPIC, "cloud"),
            (Diagnostic::TOPIC, ""),
        ] {
            assert!(
                !declaration.writes(&kernel(&CLOUD), &topic, &put(Some(key), None)),
                "`{key}` of `{topic}`"
            );
        }
        assert!(declaration.writes(&kernel(&CLOUD), &Diagnostic::TOPIC, &put(None, None)));
    }

    #[test]
    fn a_put_whose_value_is_not_its_keys_event_is_written_by_nobody() {
        let declaration = crate::test::declaration();
        let guest = crate::encode(&crate::test::status(&declaration, &GUEST));
        let line = crate::encode(&Diagnostic {
            component: SITE,
            line: String::from("a line"),
            lost: 0,
        });
        for principal in [kernel(&GUEST), Principal::Operator] {
            let honest = put(Some("guest"), Some(guest.clone()));
            assert!(
                declaration.writes(&principal, &Status::TOPIC, &honest),
                "{principal}"
            );
            for (topic, refused) in [
                (Status::TOPIC, put(Some("cloud"), Some(guest.clone()))),
                (Status::TOPIC, put(Some("guest"), Some(vec![0xff]))),
                (Status::TOPIC, put(Some("guest"), Some(line.clone()))),
                (Diagnostic::TOPIC, put(Some("guest"), Some(line.clone()))),
            ] {
                assert!(
                    !declaration.writes(&principal, &topic, &refused),
                    "{principal}: `{:?}` of `{topic}`",
                    refused.key,
                );
            }
        }
        let published = put(None, Some(line));
        assert!(declaration.writes(&kernel(&GUEST), &Diagnostic::TOPIC, &published));
    }

    #[test]
    fn the_operator_writes_any_key_and_a_component_any_key_of_a_topic_not_lockets() {
        let declaration = crate::test::declaration();
        let notes = TopicName::from_static("site.notes.v1");
        for (topic, key) in [(Status::TOPIC, "guest"), (Build::TOPIC, "anything")] {
            assert!(declaration.writes(&Principal::Operator, &topic, &put(Some(key), None)));
        }
        let note = put(Some("cloud"), Some(vec![1]));
        assert!(declaration.writes(&kernel(&GUEST), &notes, &note));
    }

    #[test]
    fn only_the_operator_publishes_a_declaration() {
        let declaration = crate::test::declaration();
        let Signed { envelope, .. } =
            Envelope::seal(&declaration, &crate::test::root(0).child(&LOCKET));
        let (topic, published) = (Envelope::TOPIC, put(None, Some(crate::encode(&envelope))));
        assert!(declaration.writes(&Principal::Operator, &topic, &published));
        for host in [CLOUD, GUEST, LAPTOP] {
            assert!(
                !declaration.writes(&kernel(&host), &topic, &published),
                "{host}"
            );
        }
    }

    #[test]
    fn a_component_at_the_operators_site_writes_no_key_of_lockets_topics() {
        let declaration = crate::test::declaration();
        let operators = Principal::Component(Placement {
            component: KERNEL,
            site: Site::Operator,
        });
        let guest = crate::encode(&crate::test::status(&declaration, &GUEST));
        for (topic, put) in [
            (Status::TOPIC, put(Some("guest"), Some(guest))),
            (Diagnostic::TOPIC, put(None, None)),
            (Envelope::TOPIC, put(None, None)),
        ] {
            assert!(!declaration.writes(&operators, &topic, &put), "`{topic}`");
            assert!(
                declaration.writes(&Principal::Operator, &topic, &put),
                "`{topic}`"
            );
        }
        let notes = TopicName::from_static("site.notes.v1");
        assert!(declaration.writes(&operators, &notes, &put(Some("a"), Some(vec![1]))));
    }

    #[test]
    fn a_read_grant_reads_and_a_write_grant_reads_and_writes() {
        let named = TopicName::from_static("site.uploads.v1");
        let granted = |mode| BTreeMap::from([(named.clone(), mode)]);
        let uses = |grants: Grants| [Mode::Read, Mode::Write].map(|how| grants.uses(&named, how));
        for mode in [Mode::Read, Mode::Write] {
            let topic = Grants {
                topics: granted(mode),
                ..Grants::default()
            };
            let expected = [true, mode == Mode::Write];
            assert_eq!(uses(topic), expected);
        }
        assert_eq!(uses(Grants::default()), [false, false]);
    }

    #[test]
    fn an_item_opens_only_for_its_host_component_and_name() {
        let (cloud, guest) = (canonical().child(&CLOUD), canonical().child(&GUEST));
        let nixos = name("nixos");
        let sealed = Item::seal(&cloud, &nixos, "token", b"re_123");
        let opened = Item::open(&cloud, &nixos, "token", &sealed);
        assert_eq!(*opened.expect("its host, component and name"), b"re_123");
        for (host, component, item) in [
            (&guest, &nixos, "token"),
            (&cloud, &SITE, "token"),
            (&cloud, &nixos, "key"),
        ] {
            let opened = Item::open(host, component, item, &sealed);
            assert_matches!(opened, Err(identity::Error::Open));
        }
    }

    /// Returns the declaration of the locket `home` with `serial` and no other contents.
    fn empty(serial: u64) -> Declaration {
        Declaration {
            locket: name("home"),
            serial,
            hosts: BTreeMap::new(),
            database: name("home"),
            replicas: Vec::new(),
            bucket: None,
            builders: Vec::new(),
            operator_key: crate::test::operator_key(),
            edges: Vec::new(),
            components: BTreeMap::new(),
            topics: BTreeMap::new(),
        }
    }

    proptest! {
        // A locket's signature of an envelope verifies only under that locket's id, and only for
        // that envelope.
        #[test]
        fn a_declaration_opens_under_its_locket_alone(
            seed in any::<u8>(),
            other in any::<u8>(),
            serial in any::<u64>(),
            elsewhere in any::<u64>(),
        ) {
            prop_assume!(seed != other && serial != elsewhere);
            let (seed, other) = (locket(seed), locket(other));
            let declaration = empty(serial);
            let Signed { envelope, body } = Envelope::seal(&declaration, &seed);
            let id = seed.id();
            prop_assert_eq!(envelope.open(&body, &id).expect("it opens"), declaration);
            let moved = Envelope {
                serial: elsewhere,
                ..envelope.clone()
            };
            prop_assert!(matches!(moved.open(&body, &id), Err(Unopened::Signature(_))));
            prop_assert!(matches!(envelope.open(&body, &other.id()), Err(Unopened::Signature(_))));
            let unprefixed = Envelope {
                signature: seed.sign(&envelope.message()[ENVELOPE.len()..]).to_bytes().to_vec(),
                ..envelope.clone()
            };
            prop_assert!(matches!(unprefixed.open(&body, &id), Err(Unopened::Signature(_))));
            let cut = Envelope {
                signature: envelope.signature[1..].to_vec(),
                ..envelope
            };
            prop_assert!(matches!(cut.open(&body, &id), Err(Unopened::Signature(_))));
        }
    }

    /// Each format with the structural hash of the declaration's shape in it, from format 1. A
    /// changed shape is a new format: `FORMAT` is raised and its entry added, and no entry
    /// changes.
    const SHAPES: [(u32, &str); 1] = [(1, "82f171a4dab817df")];

    #[test]
    fn the_format_belongs_to_the_declarations_shape() {
        let formats: Vec<u32> = SHAPES.iter().map(|(format, _)| *format).collect();
        let expected: Vec<u32> = (1..=FORMAT).collect();
        assert_eq!(
            formats, expected,
            "an entry of `SHAPES` for each format to `FORMAT`"
        );
        let shape = hex(&crate::schema_hash::<Declaration>());
        assert_eq!(
            SHAPES.last().map(|(_, shape)| *shape),
            Some(shape.as_str()),
            "the declaration's shape is not format {FORMAT}'s: raise `FORMAT` and add its entry"
        );
    }

    #[test]
    fn schemas() {
        expect![[r#"
            Envelope 508384c7573d03f6
            System 041a81326827d4dc
            Declaration 82f171a4dab817df
            Host 3d9f505c5c9abad6
            Platform 4ca45adfd164c8cd
            Machine b8be30b0b91c6c78
            Component e3bea7b397cfc708
            Instance bc5994178a4ab93e
            Source 7b97a36c0cd0e7c5
            World 8f906a1f47187c91
            Item 4c937fd54c0dc375
            Grants 9a2bd8eac5e89a1f
            Mode 1d104b3630824737
            Forward 536f9e577be55cad
            Tls 768569c6ee8816d3
        "#]]
        .assert_eq(&schemas!(
            Envelope,
            System,
            Declaration,
            Host,
            Platform,
            Machine,
            Component,
            Instance,
            Source,
            World,
            Item,
            Grants,
            Mode,
            Forward,
            Tls,
        ));
    }
}
