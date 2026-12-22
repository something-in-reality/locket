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
//! A component's [`World`] lists the interfaces it imports and exports, and its [`Connections`]
//! the component that answers each import, with the names it may be called with. A user of a host has
//! the connections that every user has ([`Declaration::users`]), unless the host is an edge, which
//! faces the internet. Every kernel decides by [`Declaration::admits`] alone whether a caller may
//! make a call.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::str::FromStr;

use http::uri::Authority;
use identity::{Format as _, Id, Locket, Sealed, Seed, Signature};
use postcard_schema::Schema;
use serde::{Deserialize, Serialize};
use zeroize::Zeroizing;

use crate::connection::{Connections, Refused};
use crate::database::{Hash, Put};
use crate::dns::Record;
use crate::edge::Destination;
use crate::{
    Caller, Event, Hostname, Interface, Name, ParseError, Result, Retention, Site, TopicName,
    UserName, nix,
};

/// The format of the [`Declaration`] this crate reads and writes: the `format` of each
/// [`Envelope`] it seals. A change to the declaration's shape is a new format.
pub const FORMAT: u32 = 2;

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
}

/// The configuration of the whole system: hosts, components, topics, and, for each component,
/// what it is connected to.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Schema)]
pub struct Declaration {
    /// The locket's name.
    pub locket: Name,
    /// The serial of the declaration it replaces, plus one.
    pub serial: u64,
    /// Each host, by name.
    pub hosts: BTreeMap<Name, Host>,
    /// The host of the database, its primary: it appends every event.
    pub database: Name,
    /// The database's followers: each stores every event and body of the primary, and can be
    /// declared the primary in its place.
    pub replicas: Vec<Name>,
    /// The bucket in which the database keeps bodies, or `None` to keep them on the disk of each
    /// host that stores the database.
    pub bucket: Option<Bucket>,
    /// The builders: the locket's builder, then each host of a platform it does not build, which
    /// builds its own system. The first builder of a platform realises each derivation for that
    /// platform ([`Declaration::builds`]).
    pub builders: Vec<Builder>,
    /// The public key with which the command signs each store object it adds to a builder's
    /// store through `locket:nix/copy`, which accepts no other: the key that `kernel`, the
    /// command, derives at the operator's site for
    /// [`NIX_CACHE`](identity::NIX_CACHE), named `<locket>-operator`.
    pub operator_key: nix::narinfo::CacheKey,
    /// The edges, in order: the hosts that the locket's hostnames point to and on which `edge` listens on the public ports ([`edge::Table`](crate::edge::Table)). The
    /// first one orders the certificates ([`edge::orderer`](crate::edge::orderer)).
    pub edges: Vec<Name>,
    /// What the locket's file configures of each account of a vendor, by the component of the vendor's
    /// name, which makes it, and by the account's name: the account's options as JSON, which only that
    /// component reads.
    pub accounts: BTreeMap<Name, BTreeMap<String, String>>,
    /// Each component, by name.
    pub components: BTreeMap<Name, Component>,
    /// Each topic, with its retention.
    pub topics: BTreeMap<TopicName, Retention>,
    /// What a program that runs as a user of a host ([`Host::users`]) may call, unless the host is
    /// an edge.
    pub users: Connections,
}

/// A host that builds, the platforms it builds, and the key that signs what it serves.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Schema)]
pub struct Builder {
    /// The host.
    pub host: Name,
    /// The platforms it builds.
    pub platforms: BTreeSet<Platform>,
    /// The public key of its binary cache, which signs each narinfo it serves through
    /// `locket:nix/cache`: the key that the component exporting it derives for
    /// [`NIX_CACHE`](identity::NIX_CACHE), named `<locket>-<host>`.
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
    /// The DNS records that the host's modules declare, as `locket.hostnames` configures them for its
    /// system. The records that point the hostnames at the edges are not among them.
    pub records: BTreeMap<Hostname, Vec<Record>>,
    /// The units of the host's software that reach the internet through the edge's proxy, as
    /// `locket.egress` configures them for its system: each unit, by its name, with the
    /// destinations it may reach.
    pub egress: BTreeMap<Name, BTreeSet<Destination>>,
    /// The users of the host, each of whom acts for the locket's owner where the host is no edge.
    pub users: BTreeSet<UserName>,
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
    /// Returns the authorities at which `database` reaches the bucket, which it is connected for:
    /// for a `gs://` bucket, Cloud Storage, and Google's Security Token Service, which exchanges a
    /// host's token for access to it. A bucket of any other scheme has none.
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
/// `locket:infrastructure/machine`, the account in which it creates the machine, and the settings
/// it creates the machine with.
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
    /// The component that answers each of its imports, with the names it may be called with.
    pub connections: Connections,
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
    /// `locket:key`.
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
/// through `locket:key`; on any other host it has no item of that name.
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

    /// Returns each component that `host` runs that makes what is declared: each connected by name to
    /// write [`Thing`](crate::thing::Thing).
    pub fn makers<'a>(&'a self, host: &'a Name) -> impl Iterator<Item = &'a Name> {
        let writes = |component: &Component| {
            let connections = &component.instance.connections;
            let names =
                connections.names(&crate::interface::database::WRITE, &crate::native::DATABASE);
            let topic = crate::thing::Thing::TOPIC;
            (names.iter()).any(|names| names.one() == Some(topic.as_str()))
        };
        let placed = self.components.iter();
        let makers =
            placed.filter(move |(_, component)| component.runs_on(host) && writes(component));
        makers.map(|(name, _)| name)
    }

    /// Checks a call by `caller` of `interface` of the component `target`, with `name` as its
    /// first argument if that is a string.
    ///
    /// The operator, the command, may make any call. A component may make it if the declaration
    /// assigns the component to its site, and a user if their host has them ([`Declaration::has`]);
    /// and if the caller's connections admit the call ([`Connections::admits`]).
    ///
    /// # Errors
    ///
    /// Returns [`Refused`] for any other call.
    pub fn admits(
        &self,
        caller: &Caller,
        target: &Name,
        interface: &Interface,
        name: Option<&str>,
    ) -> Result<(), Refused> {
        let connections = match caller {
            Caller::Operator => return Ok(()),
            Caller::Component(placement) => {
                let component = self.components.get(&placement.component);
                let component = component.filter(|component| component.runs_at(&placement.site));
                let unconnected = || Refused::Unconnected {
                    interface: interface.clone(),
                    target: target.clone(),
                };
                &component.ok_or_else(unconnected)?.instance.connections
            }
            Caller::User { user, host } => {
                self.has(host, user)?;
                &self.users
            }
        };
        connections.admits(interface, target, name)
    }

    /// Checks that `host` has the user `user`.
    ///
    /// # Errors
    ///
    /// Returns [`Refused::User`] if it does not.
    pub fn has(&self, host: &Name, user: &UserName) -> Result<(), Refused> {
        let users = self.hosts.get(host).map(|host| &host.users);
        if users.is_some_and(|users| users.contains(user)) {
            return Ok(());
        }
        Err(Refused::User {
            host: host.clone(),
            user: user.clone(),
        })
    }
}

/// The retention period, in seconds, of a topic with a periodic retention: thirty days.
const PERIOD: u64 = 30 * 24 * 60 * 60;

/// The lifetime, in seconds, of a certificate issued by an ACME CA: ninety days.
/// `locket.certificate.v4` keeps an event for this long.
const LIFETIME: u64 = 90 * 24 * 60 * 60;

/// One of locket's own topics: its retention, and the puts it takes.
struct Own {
    topic: TopicName,
    retention: Retention,
    /// Whether the topic is keyed by host: a caller on a host writes only the keys of that host.
    hosted: bool,
    /// Returns whether a caller may write the key: one that parses as the key of the topic's
    /// event, or `None` if the event has no key.
    key: Option<fn(&str) -> bool>,
    /// Returns whether the value is the postcard encoding of the topic's event, with that key.
    event: fn(Option<&str>, &[u8]) -> bool,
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
            hosted: false,
            key: Some(|key| key.parse::<E::Key>().is_ok()),
            event: |key, value| {
                let event = crate::decode::<E>(value);
                event.is_ok_and(|event| Some(event.key().to_string().as_str()) == key)
            },
        }
    }

    /// Returns the topic of `E`, whose keys are each a host's name, or begin with one and `/`.
    fn hosted<E: Event>(retention: Retention) -> Own
    where
        E::Key: FromStr + fmt::Display,
    {
        Own {
            hosted: true,
            ..Own::keyed::<E>(retention)
        }
    }

    /// Returns the topic of `E`, whose events have no key.
    fn keyless<E: Event<Key = ()>>(retention: Retention) -> Own {
        Own {
            topic: E::TOPIC,
            retention,
            hosted: false,
            key: None,
            event: |_, value| crate::decode::<E>(value).is_ok(),
        }
    }
}

/// Returns each of locket's own topics. A switch is kept forever, because a host records none after
/// the one that ended for the newest declaration, however long that declaration runs.
fn own() -> [Own; 8] {
    [
        Own::keyless::<Envelope>(Retention::Forever),
        Own::keyed::<nix::Build>(Retention::Period(PERIOD)),
        Own::hosted::<nix::Switch>(Retention::Forever),
        Own::hosted::<crate::kernel::Status>(Retention::Compact),
        Own::keyless::<crate::kernel::Diagnostic>(Retention::Period(PERIOD)),
        Own::keyed::<crate::certificate::Certificate>(Retention::Period(LIFETIME)),
        Own::keyed::<crate::service::Failure>(Retention::Period(PERIOD)),
        Own::hosted::<crate::thing::Thing>(Retention::Forever),
    ]
}

/// Returns each of locket's own topics with its retention.
pub fn retention() -> [(TopicName, Retention); 8] {
    own().map(|own| (own.topic, own.retention))
}

/// Returns whether `topic` takes `put` from `caller`, whose connections admit writing to the
/// topic. For one of locket's own topics, a value must be the topic's event and the key that
/// event's key. The operator may write any key. Any other caller may write a key that parses as the
/// event's; in a topic keyed by host, only one that is its own host's name, or begins with it and
/// `/`, so a component at the operator's site none. Any other topic takes every put.
pub fn takes<B>(caller: &Caller, topic: &TopicName, put: &Put<B>) -> bool {
    let mut own = own().into_iter();
    let Some(own) = own.find(|own| own.topic == *topic) else {
        return true;
    };
    let (key, value) = (put.key.as_deref(), put.value.as_deref());
    let writes = |key: &str| {
        let host = caller.host();
        *caller == Caller::Operator
            || own.key.is_some_and(|parses| parses(key))
                && (!own.hosted || host.is_some_and(|host| hosts(host, key)))
    };
    key.is_some() == own.key.is_some()
        && value.is_none_or(|value| (own.event)(key, value))
        && key.is_none_or(writes)
}

/// Returns whether `key` is of `host`: its name, or its name, `/`, and more.
fn hosts(host: &Name, key: &str) -> bool {
    key.strip_prefix(host.as_str())
        .is_some_and(|rest| rest.is_empty() || rest.starts_with('/'))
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

/// Returns each component of `components` that answers `interface` by exporting it: a component of
/// locket's, or an app where none of locket's does, so that no app answers in the place of one of
/// locket's.
pub fn exporters<'a>(
    components: impl IntoIterator<Item = (&'a Name, &'a Component)>,
    interface: &Interface,
) -> Vec<&'a Name> {
    let exporting = components.into_iter();
    let exporting = exporting.filter(|(_, component)| component.instance.world.exports(interface));
    let (apps, lockets): (Vec<_>, Vec<_>) =
        exporting.partition(|(_, component)| matches!(component.instance.source, Source::Store(_)));
    let answering = if lockets.is_empty() { apps } else { lockets };
    answering.into_iter().map(|(name, _)| name).collect()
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
    let placed = components
        .iter()
        .filter(|(_, component)| component.runs_on(host));
    let exporters = exporters(placed, interface);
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

#[cfg(test)]
mod tests {
    use std::assert_matches;

    use expect_test::expect;
    use proptest::prelude::*;

    use super::*;
    use crate::Placement;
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
    fn a_hosts_exporter_of_an_interface_is_its_one_component_that_exports_it() {
        let greeter = &Interface::from_static("test:greeter/greeter@1.0.0");
        let mut declaration = declaration();
        let site = declaration
            .components
            .get_mut(&SITE)
            .expect("the app `site`");
        site.instance.world.exports.push(greeter.clone());
        let components = &declaration.components;
        assert_matches!(exporter(components, &CLOUD, greeter), Ok(name) if *name == SITE);
        assert_matches!(
            exporter(components, &LAPTOP, greeter),
            Err(Unexported::Absent { host, .. }) if host == LAPTOP
        );
        let blog = Name::from_static("blog");
        let other = declaration.components[&SITE].clone();
        declaration.components.insert(blog.clone(), other);
        assert_matches!(
            exporter(&declaration.components, &CLOUD, greeter),
            Err(Unexported::Several { host, exporters, .. })
                if host == CLOUD && exporters == [blog, SITE]
        );
    }

    #[test]
    fn a_component_is_admitted_at_its_site_as_its_connections_say() {
        let mut declaration = declaration();
        let read = &interface::database::READ;
        let notes = "notes.*".parse().expect("names");
        let site = declaration.components.get_mut(&SITE).expect("the app");
        site.instance.connections = Connections::default().with(read.clone(), DATABASE, [notes]);
        let admits = |component: Name, site: Site, target: &Name, name| {
            let caller = Caller::Component(Placement { component, site });
            declaration.admits(&caller, target, read, Some(name))
        };
        let on = Site::Host;
        assert_eq!(admits(SITE, on(CLOUD), &DATABASE, "notes.note.v1"), Ok(()));
        assert_matches!(
            admits(SITE, on(CLOUD), &DATABASE, "locket.switch.v4"),
            Err(Refused::Name { .. })
        );
        for (component, site, target) in [
            (SITE, on(LAPTOP), &DATABASE),
            (SITE, Site::Operator, &DATABASE),
            (SITE, on(CLOUD), &KERNEL),
            (Name::from_static("absent"), on(CLOUD), &DATABASE),
        ] {
            assert_matches!(
                admits(component, site, target, "notes.note.v1"),
                Err(Refused::Unconnected { .. })
            );
        }
    }

    #[test]
    fn a_user_is_admitted_from_a_host_that_has_them_as_every_users_connections_say() {
        let mut declaration = declaration();
        let read = &interface::database::READ;
        let user = |name: &str| name.parse::<UserName>().expect("a user");
        let notes = "notes.*".parse().expect("names");
        declaration.users = Connections::default().with(read.clone(), DATABASE, [notes]);
        let laptop = declaration.hosts.get_mut(&LAPTOP).expect("the laptop");
        laptop.users = BTreeSet::from([user("alice")]);
        let admits = |name: &str, host: Name, topic| {
            let user = user(name);
            declaration.admits(&Caller::User { user, host }, &DATABASE, read, Some(topic))
        };
        assert_eq!(admits("alice", LAPTOP, "notes.note.v1"), Ok(()));
        assert_matches!(
            admits("alice", LAPTOP, "locket.switch.v4"),
            Err(Refused::Name { .. })
        );
        for (name, host) in [("bob", LAPTOP), ("root", LAPTOP), ("alice", CLOUD)] {
            let refused = admits(name, host.clone(), "notes.note.v1");
            assert_matches!(refused, Err(Refused::User { .. }), "{name}@{host}");
        }
    }

    #[test]
    fn an_instance_of_the_database_is_called_by_another_alone() {
        let declaration = declaration();
        let admits = |component: Name| {
            let caller = Caller::Component(Placement {
                component,
                site: Site::Host(CLOUD),
            });
            let peer = &interface::database::PEER;
            declaration.admits(&caller, &DATABASE, peer, None)
        };
        assert_eq!(admits(DATABASE), Ok(()));
        assert_matches!(admits(KERNEL), Err(Refused::Unconnected { .. }));
        assert_matches!(admits(SITE), Err(Refused::Unconnected { .. }));
    }

    #[test]
    fn the_operator_is_admitted_everywhere() {
        let declaration = declaration();
        for (target, component) in &declaration.components {
            let world = &component.instance.world;
            for interface in world.imports.iter().chain(&world.exports) {
                for name in [None, Some("locket.switch.v4")] {
                    let admitted = declaration.admits(&Caller::Operator, target, interface, name);
                    assert_eq!(admitted, Ok(()));
                }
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
    fn kernel(host: &Name) -> Caller {
        Caller::Component(Placement {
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
    fn a_topic_keyed_by_host_takes_the_keys_of_the_writers_host_alone() {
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
                    let taken = takes(&kernel(&host), topic, put);
                    assert_eq!(taken, host == key, "{host}: `{key}` of `{topic}`");
                }
            }
        }
    }

    #[test]
    fn a_key_is_of_a_host_if_it_is_its_name_or_begins_with_it_and_a_slash() {
        for key in ["guest", "guest/", "guest/postgresql.service"] {
            assert!(hosts(&GUEST, key), "`{key}`");
        }
        for key in [
            "",
            "/",
            "gues",
            "guests",
            "guest-2/unit",
            "cloud/guest",
            "Guest",
        ] {
            assert!(!hosts(&GUEST, key), "`{key}`");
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
    fn a_build_and_a_certificate_are_written_from_any_site() {
        let derivation = built("system-cloud-1", Platform::Aarch64Linux).derivation;
        let build = Put::<()>::set(&Build {
            derivation: derivation.path,
            serial: 1,
            stage: nix::BuildStage::Building,
        });
        let certificate = Put::<()>::set(&Certificate {
            name: crate::test::HOSTNAME,
            chain: String::new(),
        });
        for caller in [kernel(&CLOUD), kernel(&LAPTOP), at_operators_site()] {
            assert!(takes(&caller, &Build::TOPIC, &build), "{caller}");
            let taken = takes(&caller, &Certificate::TOPIC, &certificate);
            assert!(taken, "{caller}");
        }
    }

    /// Returns the component `kernel` as if it ran at the operator's site.
    fn at_operators_site() -> Caller {
        Caller::Component(Placement {
            component: KERNEL,
            site: Site::Operator,
        })
    }

    #[test]
    fn a_key_that_does_not_parse_as_its_events_is_written_by_no_host() {
        for (topic, key) in [
            (Status::TOPIC, "not a name"),
            (Build::TOPIC, "cloud"),
            (Certificate::TOPIC, "Not a hostname"),
            (Diagnostic::TOPIC, "cloud"),
            (Diagnostic::TOPIC, ""),
        ] {
            assert!(
                !takes(&kernel(&CLOUD), &topic, &put(Some(key), None)),
                "`{key}` of `{topic}`"
            );
        }
        assert!(takes(&kernel(&CLOUD), &Diagnostic::TOPIC, &put(None, None)));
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
        for caller in [kernel(&GUEST), Caller::Operator] {
            let honest = put(Some("guest"), Some(guest.clone()));
            assert!(takes(&caller, &Status::TOPIC, &honest), "{caller}");
            for (topic, refused) in [
                (Status::TOPIC, put(Some("cloud"), Some(guest.clone()))),
                (Status::TOPIC, put(Some("guest"), Some(vec![0xff]))),
                (Status::TOPIC, put(Some("guest"), Some(line.clone()))),
                (Diagnostic::TOPIC, put(Some("guest"), Some(line.clone()))),
            ] {
                assert!(
                    !takes(&caller, &topic, &refused),
                    "{caller}: `{:?}` of `{topic}`",
                    refused.key,
                );
            }
        }
        let published = put(None, Some(line));
        assert!(takes(&kernel(&GUEST), &Diagnostic::TOPIC, &published));
    }

    #[test]
    fn the_operator_writes_any_key_and_a_component_any_key_of_a_topic_not_lockets() {
        let notes = TopicName::from_static("site.notes.v1");
        for (topic, key) in [(Status::TOPIC, "guest"), (Build::TOPIC, "anything")] {
            assert!(takes(&Caller::Operator, &topic, &put(Some(key), None)));
        }
        let note = put(Some("cloud"), Some(vec![1]));
        assert!(takes(&kernel(&GUEST), &notes, &note));
    }

    #[test]
    fn a_user_writes_the_keys_of_their_host_alone() {
        let declaration = crate::test::declaration();
        let guest = crate::encode(&crate::test::status(&declaration, &GUEST));
        let status = put(Some("guest"), Some(guest));
        let root = |host: Name| Caller::User {
            user: "root".parse().expect("a user"),
            host,
        };
        assert!(takes(&root(GUEST), &Status::TOPIC, &status));
        assert!(!takes(&root(CLOUD), &Status::TOPIC, &status));
    }

    #[test]
    fn a_component_at_the_operators_site_writes_no_key_of_a_host() {
        let declaration = crate::test::declaration();
        let guest = crate::encode(&crate::test::status(&declaration, &GUEST));
        let status = put(Some("guest"), Some(guest));
        assert!(!takes(&at_operators_site(), &Status::TOPIC, &status));
        assert!(takes(&Caller::Operator, &Status::TOPIC, &status));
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
            accounts: BTreeMap::new(),
            components: BTreeMap::new(),
            topics: BTreeMap::new(),
            users: Connections::default(),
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
    const SHAPES: [(u32, &str); 2] = [(1, "82f171a4dab817df"), (2, "5b1ed1c97525c27f")];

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
            Declaration 5b1ed1c97525c27f
            Host d799f5dd8afd77c6
            Platform 4ca45adfd164c8cd
            Machine b8be30b0b91c6c78
            Component 0b9285957581acc2
            Instance 3c89d946ddd5f359
            Source 7b97a36c0cd0e7c5
            World 8f906a1f47187c91
            Item 4c937fd54c0dc375
            Connections 1c28417ded084cb0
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
            Connections,
            Forward,
            Tls,
        ));
    }
}
