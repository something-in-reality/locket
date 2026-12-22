//! The configuration of the whole system, signed.
//!
//! A [`Declaration`] is the locket's file and the worlds, evaluated and built: every host, every
//! component, every topic, and what each component may access. It is the body of an [`Envelope`],
//! whose layout never changes, so a kernel of any version verifies an envelope and learns each host's
//! system, and reads the body only if it knows its [`FORMAT`].
//!
//! The locket's key signs a locket's first declaration, and each that makes a host. Any other is
//! signed by the host that a user deploys from ([`Signer`]). A kernel accepts a declaration newer
//! than its own ([`Envelope::newer`]) by one check, [`Envelope::verify`]. The kernel of the database's
//! host publishes the envelope of each declaration it runs.
//!
//! A component's [`World`] lists the interfaces it imports and exports, and that is its permission:
//! it may call what its world imports, of a component whose world exports it ([`admits`]). A user
//! whom the declaration lists on their host may call whatever a component exports. Every kernel
//! decides by [`Declaration::admits`] whether a caller may make a call, and the database by
//! [`Declaration::owns`] whether a topic is the caller's.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::str::FromStr;

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use identity::{FilesKey, Format as _, Id, Level, Locket, Sealed, Seed, Signature};
use postcard_schema::Schema;
use serde::{Deserialize, Serialize};
use zeroize::Zeroizing;

use crate::database::{Hash, Put};
use crate::dns::Record;
use crate::edge::Destination;
use crate::interface::programs;
use crate::{
    Caller, Event, Hostname, Interface, Name, ParseError, Placement, Result, Retention, TopicName,
    UserName, interface, nix,
};

/// The format of the [`Declaration`] this crate reads and writes: the `format` of each
/// [`Envelope`] it seals. A change to the declaration's shape is a new format.
pub const FORMAT: u32 = 1;

/// What every version of locket reads of a declaration. Its layout never changes.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Schema)]
#[cfg_attr(any(test, feature = "test-utils"), derive(proptest_derive::Arbitrary))]
pub struct Envelope {
    /// The serial of the declaration: one above that of the declaration it was made from.
    pub serial: u64,
    /// The digest of the declaration it was made from, or `None` if it was made from none.
    pub base: Option<Vec<u8>>,
    /// The system of each host that has one, by the host's name.
    pub systems: BTreeMap<Name, System>,
    /// The format of the body ([`FORMAT`] for this crate's).
    pub format: u32,
    /// The BLAKE3 hash of the body, 32 bytes.
    pub digest: Vec<u8>,
    /// Who deployed it, whose host signed the envelope, or `None` if the locket's key signed it.
    pub signer: Option<Signer>,
    /// The signature of every other field.
    pub signature: Vec<u8>,
}

/// The user who deployed a declaration, whose host signed it for them.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Schema)]
#[cfg_attr(any(test, feature = "test-utils"), derive(proptest_derive::Arbitrary))]
pub struct Signer {
    /// The user.
    pub user: UserName,
    /// The host.
    pub host: Name,
}

impl fmt::Display for Signer {
    /// Writes `alice@laptop`.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}@{}", self.user, self.host)
    }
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

/// The prefix of every message that is signed for an envelope, so that a signature of an envelope
/// cannot be valid for any other message.
const ENVELOPE: &[u8] = b"locket 2026-12-22 envelope";

impl From<&Built> for System {
    /// Returns the path and the derivation of `built`, without its platform.
    fn from(built: &Built) -> System {
        System {
            path: built.path.clone(),
            derivation: built.derivation.path.clone(),
        }
    }
}

/// Why a declaration does not open ([`Signed::open`]).
#[derive(Debug, thiserror::Error)]
pub enum Unopened {
    /// The envelope's signature is not the signer's.
    #[error("the declaration's signature is not valid")]
    Signature(#[source] identity::Error),
    /// The declaration before does not have the user it is signed for.
    #[error("the declaration is signed for a user who may not deploy")]
    Signer(#[source] Refused),
    /// A host signed it, and no declaration says which hosts may.
    #[error("the locket's key did not sign the declaration")]
    Unsigned,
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

/// A declaration as it is signed, stored and handed over: its envelope, and its body, the
/// declaration's encoding in the envelope's format.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Schema)]
pub struct Signed {
    /// The envelope.
    pub envelope: Envelope,
    /// The body.
    pub body: Vec<u8>,
}

impl Signed {
    /// Returns `declaration`, made from the declaration whose envelope is `base`, with an envelope
    /// that nobody has signed.
    #[must_use]
    pub fn draft(declaration: &Declaration, base: Option<&Envelope>) -> Signed {
        let body = crate::encode(declaration);
        let envelope = Envelope {
            serial: declaration.serial,
            base: base.map(|base| base.digest.clone()),
            systems: declaration.systems(),
            format: FORMAT,
            digest: Hash::of(&body).0.to_vec(),
            signer: None,
            signature: Vec::new(),
        };
        Signed { envelope, body }
    }

    /// Returns the declaration, whoever signed it.
    ///
    /// # Errors
    ///
    /// Returns, in the order checked, [`Unopened::Digest`], [`Unopened::Format`] for a body of
    /// another format, [`Unopened::Decode`] and [`Unopened::Mismatch`].
    pub fn read(&self) -> Result<Declaration, Unopened> {
        let Signed { envelope, body } = self;
        if Hash::of(body).0[..] != envelope.digest[..] {
            return Err(Unopened::Digest);
        }
        if envelope.format != FORMAT {
            return Err(Unopened::Format(envelope.format));
        }
        let declaration: Declaration = crate::decode(body).map_err(Unopened::Decode)?;
        if declaration.serial != envelope.serial || declaration.systems() != envelope.systems {
            return Err(Unopened::Mismatch);
        }
        Ok(declaration)
    }

    /// Returns the declaration, if its signer may sign it ([`Envelope::verify`]).
    ///
    /// # Errors
    ///
    /// Returns the errors of [`Envelope::verify`], then of [`Signed::read`].
    pub fn open(
        &self,
        locket: &Id<Locket>,
        before: Option<&Declaration>,
    ) -> Result<Declaration, Unopened> {
        self.envelope.verify(locket, before)?;
        self.read()
    }
}

impl Envelope {
    /// Returns `declaration`, made from none, signed by the locket seed `locket`.
    #[must_use]
    pub fn seal(declaration: &Declaration, locket: &Seed<Locket>) -> Signed {
        let Signed { envelope, body } = Signed::draft(declaration, None);
        let envelope = envelope.sign(None, locket);
        Signed { envelope, body }
    }

    /// Returns the envelope signed by `seed`: that of the host of `signer`, or, without one, the
    /// locket's.
    #[must_use]
    pub fn sign<L: Level>(mut self, signer: Option<Signer>, seed: &Seed<L>) -> Envelope {
        self.signer = signer;
        self.signature = seed.sign(&self.message()).to_bytes().to_vec();
        self
    }

    /// Returns the message that is signed: [`ENVELOPE`], then the postcard encoding of every field
    /// but the signature.
    fn message(&self) -> Vec<u8> {
        let Envelope {
            serial,
            base,
            systems,
            format,
            digest,
            signer,
            signature: _,
        } = self;
        let signed = (serial, base, systems, format, digest, signer);
        [ENVELOPE, &crate::encode(&signed)].concat()
    }

    /// Checks that the envelope's signer may sign it: the locket whose id is `locket`, or a host
    /// that has the user who deployed it in `before`, the declaration that it follows.
    ///
    /// A host learns that another was removed only from a declaration. So a removed host can still
    /// hand one that it signed to a host that has been off since before the removal, which runs that
    /// until it is handed a newer one.
    ///
    /// # Errors
    ///
    /// Returns [`Unopened::Unsigned`] for a host's signature without a declaration `before`,
    /// [`Unopened::Signer`] if that does not have the user, and [`Unopened::Signature`] for a
    /// signature of another key.
    pub fn verify(
        &self,
        locket: &Id<Locket>,
        before: Option<&Declaration>,
    ) -> Result<(), Unopened> {
        let signature = <[u8; 64]>::try_from(self.signature.as_slice())
            .map_err(|_| Unopened::Signature(identity::Error::Signature))?;
        let (message, signature) = (self.message(), Signature::from_bytes(&signature));
        let verified = match &self.signer {
            None => locket.verify(&message, &signature),
            Some(signer) => {
                let before = before.ok_or(Unopened::Unsigned)?;
                let host = before.has(&signer.host, &signer.user);
                let host = host.map_err(Unopened::Signer)?;
                host.id.verify(&message, &signature)
            }
        };
        verified.map_err(Unopened::Signature)
    }

    /// Returns whether the declaration is newer than that of `other`: every host moves to the newest
    /// alone, so two that are signed at the same moment on two hosts end on the same one everywhere.
    /// The newer has the higher serial, or the higher digest at the same one.
    #[must_use]
    pub fn newer(&self, other: &Envelope) -> bool {
        (self.serial, &self.digest) > (other.serial, &other.digest)
    }
}

impl Event for Envelope {
    const TOPIC: TopicName = TopicName::from_static("locket.declaration.v1");
    type Key = ();

    fn key(&self) {}
}

/// The configuration of the whole system: its hosts and its components.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Schema)]
pub struct Declaration {
    /// The locket's name.
    pub locket: Name,
    /// The serial of the declaration it replaces, plus one.
    pub serial: u64,
    /// Each host, by name.
    pub hosts: BTreeMap<Name, Host>,
    /// The host that runs the database, and keeps its events and files on its own disk.
    pub database: Name,
    /// The builder, which each other host copies its builds from.
    pub builder: Builder,
    /// The edge, if the locket has one: the host that the locket's hostnames point to. There, `edge`
    /// listens on the public ports ([`edge::Table`](crate::edge::Table)) and orders the certificates.
    pub edge: Option<Name>,
    /// What the locket's file configures of each account of a vendor, by the component of the vendor's
    /// name, which makes it, and by the account's name: the account's options as JSON, which only that
    /// component reads.
    pub accounts: BTreeMap<Name, BTreeMap<String, String>>,
    /// Each component, by name.
    pub components: BTreeMap<Name, Component>,
}

/// The host that builds each app, and the system of each host of its own platform. A host of another
/// platform builds its own system ([`Declaration::builds_own`]).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Schema)]
pub struct Builder {
    /// The host.
    pub host: Name,
    /// The public key that each host requires of what it copies from the builder: that of the key
    /// that the component exporting `locket:builder/store` derives for
    /// [`SIGNER`](nix::SIGNER), named `<locket>-<host>`.
    pub key: nix::PublicKey,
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
    /// The machine that a component makes, or `None` for one that a person installs.
    pub machine: Option<Machine>,
    /// The hostnames that the host's modules serve, as `locket.serve` configures them for its
    /// system: each public port of each hostname, on which the edge serves it, with where on this
    /// host and how the edge forwards it.
    pub serve: BTreeMap<Hostname, BTreeMap<u16, Forward>>,
    /// The DNS records that the host's modules declare, as `locket.hostnames` configures them for its
    /// system. The records that point the hostnames at the edge are not among them.
    pub records: BTreeMap<Hostname, Vec<Record>>,
    /// The units of the host's software that reach the internet through the edge's proxy, as
    /// `locket.egress` configures them for its system: each unit, by its name, with the
    /// destinations it may reach.
    pub egress: BTreeMap<Name, BTreeSet<Destination>>,
    /// The buckets that the host's services write, by the name that its modules give each in
    /// `locket.buckets`.
    pub buckets: BTreeMap<String, Bucket>,
    /// The users of the host, each of whom acts for the locket's owner where the host is no edge.
    pub users: BTreeSet<UserName>,
    /// The key of the locket's sealed files, sealed to the host ([`FilesKey::share`]): the encoding of
    /// an `identity::Sealed`. Only the locket's key makes it, so a later declaration has the same.
    pub key: Vec<u8>,
    /// The public key, as a JWK, that verifies the tokens of the host's components: the P-256 key of
    /// the host's seed. Only the locket's key makes it, so a later declaration has the same.
    pub tokens: String,
    /// The files of the host's secrets directory that hold no secret, by path, which `nixos` or
    /// `nix-darwin` places beside the ones sealed to it.
    pub files: BTreeMap<String, File>,
}

/// A file that a component places on a host, whose contents are no secret.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Schema)]
pub enum File {
    /// It holds this text.
    Text(String),
    /// It holds a token for this audience, which the component keeps fresh.
    Token(String),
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

/// A store path and the derivation that builds it: a host's system, or an app.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize, Schema)]
pub struct Built {
    /// The store path.
    pub path: nix::StorePath,
    /// The derivation that builds the store path.
    pub derivation: nix::Derivation,
}

/// The platform of a host.
#[derive(
    Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize, Schema,
)]
pub enum Platform {
    /// `aarch64-linux`.
    Aarch64Linux,
    /// `x86_64-linux`.
    X8664Linux,
    /// `aarch64-darwin`.
    Aarch64Darwin,
}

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

/// The machine of a host, which a component makes of an image and the host's credential, and which
/// then joins the locket.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Schema)]
pub struct Machine {
    /// The component that makes it, named after its vendor, such as `google-cloud`.
    pub provider: Name,
    /// Where the component makes it: an account of the vendor's, a name of `accounts.<provider>`,
    /// or the host whose hypervisor runs it.
    pub place: String,
    /// The machine's settings, as JSON: the options of `hosts.<host>.machine.<provider>` but its
    /// place, which only the component reads.
    pub settings: String,
    /// The ports that the machine's network admits from any address.
    pub ports: Ports,
    /// The image that the machine's disk is made from.
    pub image: Image,
}

/// A bucket of object storage that a component makes for the services of one host.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Schema)]
pub struct Bucket {
    /// The component that makes it, named after its vendor, such as `google-cloud`.
    pub provider: Name,
    /// The account of the vendor's that it is made in, a name of `accounts.<provider>`.
    pub place: String,
    /// Its name there: `<place>-<locket>-<host>-<bucket>`.
    pub name: String,
    /// Who writes it.
    pub writer: Writer,
}

/// The component that places a host's files, as the vendor of a bucket knows it: by the tokens that
/// its kernel signs for it with the host's key ([`Host::tokens`]), which the vendor exchanges for access
/// to the bucket.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Schema)]
pub struct Writer {
    /// The issuer of the tokens, an HTTPS URL.
    pub issuer: String,
    /// The subject of the tokens, such as `component:nixos@cloud`.
    pub subject: String,
}

/// Ports of a host, by protocol.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, Schema)]
#[serde(deny_unknown_fields)]
pub struct Ports {
    /// The TCP ports.
    pub tcp: BTreeSet<u16>,
    /// The UDP ports.
    pub udp: BTreeSet<u16>,
}

impl Ports {
    /// Returns whether there is no port.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.tcp.is_empty() && self.udp.is_empty()
    }
}

/// The disk image of a platform, a zstd frame of a raw GPT disk, which every machine of the platform
/// is made from.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Schema)]
pub struct Image {
    /// Where it is published.
    pub url: String,
    /// The digest of the frame.
    pub digest: Digest,
}

/// A SHA-256 digest, written `sha256-<base64>`, as nix writes one.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Schema)]
pub struct Digest(pub [u8; 32]);

impl fmt::Display for Digest {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "sha256-{}", STANDARD.encode(self.0))
    }
}

impl FromStr for Digest {
    type Err = ParseError;

    fn from_str(text: &str) -> Result<Digest, ParseError> {
        let digest = text.strip_prefix("sha256-");
        let digest = digest.and_then(|digest| STANDARD.decode(digest).ok()?.try_into().ok());
        let digest = digest.map(Digest);
        digest.ok_or_else(|| ParseError::new("a SHA-256 digest: `sha256-<base64>`", text))
    }
}

/// Returns the name of the item that is the credential of `host`, encoded, which the declaration
/// seals to the component that makes the host's machine.
#[must_use]
pub fn credential(host: &Name) -> String {
    format!("credential {host}")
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
    /// The hostnames that the component serves: `edge` sends each request for one to its
    /// `wasi:http/handler`.
    pub hostnames: Vec<Hostname>,
    /// The items sealed to the component, by name, which it opens through
    /// `locket:key`. Those of `nixos` and `nix-darwin` are each a file of the host's secrets
    /// directory, named by its path there.
    pub sealed: BTreeMap<String, Item>,
    /// The component's own topics, each with its retention.
    pub topics: BTreeMap<TopicName, Retention>,
}

impl Component {
    /// Returns whether the component runs on `host`.
    pub fn runs_on(&self, host: &Name) -> bool {
        self.hosts.contains(host)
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
/// version, such as `wasi:http/handler@0.3.2` or `locket:database/read@3.0.0`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, Schema)]
pub struct World {
    /// The imported interfaces.
    pub imports: Vec<Interface>,
    /// The exported interfaces.
    pub exports: Vec<Interface>,
}

impl World {
    /// Returns whether the world imports `interface`, at its version or an earlier one that it
    /// serves ([`Interface::serves`]).
    #[must_use]
    pub fn imports(&self, interface: &Interface) -> bool {
        (self.imports.iter()).any(|import| interface.serves(import))
    }

    /// Returns whether the world exports an interface that serves an import of `interface`
    /// ([`Interface::serves`]).
    #[must_use]
    pub fn exports(&self, interface: &Interface) -> bool {
        (self.exports.iter()).any(|export| export.serves(interface))
    }

    /// Returns whether the component is `root` on its hosts: it imports `locket:programs/unsafe`, which runs
    /// any program. It has its host's whole disk for the same reason.
    #[must_use]
    pub fn is_root(&self) -> bool {
        self.imports(&programs::UNSAFE)
    }
}

/// An item of a component: the secret that it is on each host it is for, by the host's name. The
/// component opens it on each of those hosts through `locket:key`; on any other host it has no item of
/// that name.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, Schema)]
pub struct Item(pub BTreeMap<Name, Secret>);

/// A secret of a component on a host, as a declaration has it. The host opens each with its own seed
/// and [`Host::key`], and no other key makes one but for [`Secret::Sealed`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Schema)]
pub enum Secret {
    /// A sealed file of the locket's directory.
    File {
        /// The file's path in the directory.
        path: String,
        /// What the file holds: the encoding of an `identity::Sealed` under the files' key.
        sealed: Vec<u8>,
    },
    /// The private key of this name, which the files' key derives ([`FilesKey::private_key`]).
    Key(String),
    /// The host's password of this name ([`Seed::password`]).
    Password(String),
    /// A value that the locket's key sealed to the host alone ([`Item::seal`]).
    Sealed(Vec<u8>),
}

impl Secret {
    /// Returns the secret, the item `item` of the component `component` on the host whose seed is
    /// `host` and whose [`Host::key`] is `key`. It is zeroized when dropped.
    ///
    /// # Errors
    ///
    /// Returns [`identity::Error::Decode`] if what is sealed is not a sealed value, and
    /// [`identity::Error::Open`] if it does not open.
    pub fn open(
        &self,
        host: &Seed<identity::Host>,
        key: &[u8],
        component: &Name,
        item: &str,
    ) -> identity::Result<Zeroizing<Vec<u8>>> {
        let files = || FilesKey::shared(host, &Sealed::decode(key)?);
        match self {
            Secret::File { path, sealed } => files()?.open(path, &Sealed::decode(sealed)?),
            Secret::Key(name) => {
                let key = files()?.private_key(name);
                Ok(Zeroizing::new(key.as_bytes().to_vec()))
            }
            Secret::Password(name) => Ok(Zeroizing::new(host.password(name).as_bytes().to_vec())),
            Secret::Sealed(sealed) => Item::open(host, component, item, sealed),
        }
    }
}

impl Item {
    /// Returns `value`, the item `item` of the component `component`, sealed to the host whose
    /// seed is `host`: the bytes of a [`Secret::Sealed`].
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
        let systems = self
            .hosts
            .iter()
            .filter_map(|(name, host)| Some((name.clone(), System::from(host.system.as_ref()?))));
        systems.collect()
    }

    /// Returns the host that serves a request for `component` sent from the host `from`: `from` if the
    /// component runs there, otherwise the component's first host.
    ///
    /// Returns `None` for a component that no host runs.
    pub fn host<'a>(&'a self, component: &Name, from: &'a Name) -> Option<&'a Name> {
        let component = self.components.get(component)?;
        let here = component.runs_on(from).then_some(from);
        here.or(component.hosts.first())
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

    /// Returns whether `host` builds its own system: it is not of the builder's platform, so the
    /// builder cannot.
    pub fn builds_own(&self, host: &Name) -> bool {
        let platform = |host| self.hosts.get(host).map(|host: &Host| host.platform);
        platform(host) != platform(&self.builder.host)
    }

    /// Returns each [`Built`] in the declaration, once. The builder's store has the derivation of
    /// each.
    pub fn builds(&self) -> impl Iterator<Item = &Built> {
        let systems = self.hosts.values().filter_map(|host| host.system.as_ref());
        let apps = self.components.values().filter_map(Component::built);
        let mut seen = BTreeSet::new();
        systems
            .chain(apps)
            .filter(move |built| seen.insert(&built.path))
    }

    /// Returns whether nobody has deployed the declaration: it is the locket's first, which each host
    /// starts from. Nothing outside a host is made from it, and the same files are deployed after it.
    #[must_use]
    pub fn undeployed(&self) -> bool {
        self.serial == 1
    }

    /// Returns each maker that `host` runs: each component of locket's that exports
    /// `locket:maker/look`, as every maker does.
    pub fn makers<'a>(&'a self, host: &'a Name) -> impl Iterator<Item = &'a Name> {
        let placed = (self.components.iter())
            .filter(move |(_, component)| component.runs_on(host) && component.built().is_none());
        let looks =
            |component: &Component| component.instance.world.exports(&interface::maker::LOOK);
        placed
            .filter(move |(_, component)| looks(component))
            .map(|(name, _)| name)
    }

    /// Returns each topic with its retention: locket's own, and each component's.
    pub fn topics(&self) -> BTreeMap<TopicName, Retention> {
        let components = self.components.values();
        let defined = components.flat_map(|component| component.topics.clone());
        retention().into_iter().chain(defined).collect()
    }

    /// Checks a call by `caller` of `interface` of the component `target`.
    ///
    /// A component that the declaration assigns to its host may call what its world imports
    /// ([`admits`]), and a user whom the declaration gives their host ([`Declaration::has`])
    /// whatever `target` exports. The holder of the locket's key may call what is [`held`].
    ///
    /// # Errors
    ///
    /// Returns [`Refused`] for any other call.
    pub fn admits(
        &self,
        caller: &Caller,
        target: &Name,
        interface: &Interface,
    ) -> Result<(), Refused> {
        match caller {
            Caller::Holder if held(interface) => Ok(()),
            Caller::Holder => Err(Refused::Unheld(interface.clone())),
            Caller::Component(Placement { component, host }) => {
                let placed = self.components.get(component);
                if !placed.is_some_and(|placed| placed.runs_on(host)) {
                    return Err(Refused::Unplaced);
                }
                admits(&self.components, component, target, interface)
            }
            Caller::User { user, host } => {
                self.has(host, user)?;
                exports(&self.components, target, interface)
            }
        }
    }

    /// Returns whether `topic` is `caller`'s, which alone reads and writes it. A component's own
    /// are those that its `component.toml` defines. Those of the namespace `locket` are of each of
    /// locket's own components, and of no app. A user, who acts for the locket's owner, has every
    /// topic.
    #[must_use]
    pub fn owns(&self, caller: &Caller, topic: &TopicName) -> bool {
        let Caller::Component(Placement { component, .. }) = caller else {
            return true;
        };
        self.components.get(component).is_some_and(|component| {
            if topic.namespace() == NAMESPACE {
                component.built().is_none()
            } else {
                component.topics.contains_key(topic)
            }
        })
    }

    /// Returns `host`, if it has the user `user`.
    ///
    /// # Errors
    ///
    /// Returns [`Refused::User`] if it does not.
    pub fn has(&self, host: &Name, user: &UserName) -> Result<&Host, Refused> {
        let listed = self.hosts.get(host);
        let listed = listed.filter(|host| host.users.contains(user));
        listed.ok_or_else(|| Refused::User {
            host: host.clone(),
            user: user.clone(),
        })
    }
}

/// Returns whether whoever holds the locket's key may call `interface` of any host, whatever
/// declaration the host has, if any: to log in as `root`, and to hand it its declaration. Every other
/// call is a host's, or a user's of one.
pub fn held(interface: &Interface) -> bool {
    let held = [programs::LOGIN, interface::kernel::HOST];
    held.iter().any(|held| held.serves(interface))
}

/// Why a call is refused.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum Refused {
    /// The declaration gives the host no such user.
    #[error("`{host}` has no user `{user}`")]
    User {
        /// The host.
        host: Name,
        /// The user.
        user: UserName,
    },
    /// The declaration does not place the component where it calls from.
    #[error("the declaration does not place it there")]
    Unplaced,
    /// The component's world does not import the interface.
    #[error("its world does not import `{0}`")]
    Unimported(Interface),
    /// The locket's key alone does not admit a call of the interface ([`held`]).
    #[error("the locket's key does not call `{0}`")]
    Unheld(Interface),
    /// The world of the component called does not export the interface.
    #[error("`{target}` does not export `{interface}`")]
    Unexported {
        /// The component called.
        target: Name,
        /// The interface called.
        interface: Interface,
    },
}

/// Checks a call by the component `caller` of `interface` of the component `target`, both of
/// `components`: the world of `caller` imports the interface, and that of `target` exports it.
///
/// # Errors
///
/// Returns [`Refused::Unimported`] or [`Refused::Unexported`] if not.
pub fn admits(
    components: &BTreeMap<Name, Component>,
    caller: &Name,
    target: &Name,
    interface: &Interface,
) -> Result<(), Refused> {
    let caller = components.get(caller);
    if !caller.is_some_and(|caller| caller.instance.world.imports(interface)) {
        return Err(Refused::Unimported(interface.clone()));
    }
    exports(components, target, interface)
}

/// Checks that the world of the component `target` of `components` exports `interface`.
///
/// # Errors
///
/// Returns [`Refused::Unexported`] if it does not.
fn exports(
    components: &BTreeMap<Name, Component>,
    target: &Name,
    interface: &Interface,
) -> Result<(), Refused> {
    let exporter = components.get(target);
    if exporter.is_some_and(|exporter| exporter.instance.world.exports(interface)) {
        return Ok(());
    }
    Err(Refused::Unexported {
        target: target.clone(),
        interface: interface.clone(),
    })
}

/// The namespace of locket's own topics.
pub const NAMESPACE: &str = "locket";

/// The retention period, in seconds, of a topic with a periodic retention: thirty days.
const PERIOD: u64 = 30 * 24 * 60 * 60;

/// The lifetime, in seconds, of a certificate issued by an ACME CA: ninety days.
/// `locket.certificate.v1` keeps an event for this long.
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

/// Returns each of locket's own topics.
fn own() -> [Own; 5] {
    [
        Own::keyless::<Envelope>(Retention::Forever),
        Own::hosted::<crate::kernel::Status>(Retention::Compact),
        Own::keyed::<crate::certificate::Certificate>(Retention::Period(LIFETIME)),
        Own::keyed::<crate::service::Failure>(Retention::Period(PERIOD)),
        Own::hosted::<crate::thing::Thing>(Retention::Forever),
    ]
}

/// Returns each of locket's own topics with its retention.
pub fn retention() -> [(TopicName, Retention); 5] {
    own().map(|own| (own.topic, own.retention))
}

/// Returns whether `topic` takes `put` from `caller`, whose topic it is ([`Declaration::owns`]).
/// For one of locket's own topics, a value must be the topic's event and the key that event's key.
/// A key must parse as the event's, and in a topic keyed by host be the name of the caller's own
/// host, or begin with it and `/`. Any other topic takes every put.
pub fn takes<B>(caller: &Caller, topic: &TopicName, put: &Put<B>) -> bool {
    let mut own = own().into_iter();
    let Some(own) = own.find(|own| own.topic == *topic) else {
        return true;
    };
    let (key, value) = (put.key.as_deref(), put.value.as_deref());
    let writes = |key: &str| {
        own.key.is_some_and(|parses| parses(key))
            && (!own.hosted || caller.host().is_some_and(|host| hosts(host, key)))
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

/// Returns the component of `components` that answers `interface`: the one that exports it
/// ([`exporters`]), or `None` unless there is one alone.
#[must_use]
pub fn answering<'a>(
    components: &'a BTreeMap<Name, Component>,
    interface: &Interface,
) -> Option<&'a Name> {
    match exporters(components, interface)[..] {
        [exporter] => Some(exporter),
        _ => None,
    }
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
    use crate::certificate::Certificate;
    use crate::interface::http::HANDLER as HTTP_HANDLER;
    use crate::kernel::Status;
    use crate::native::{DATABASE, KERNEL, UNSAFE};
    use crate::test::{CLOUD, GUEST, LAPTOP, LOCKET, SITE, built};
    use crate::thing::{Key, Stage, Thing, Whose};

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

    /// The user `alice` of `laptop`.
    fn alice() -> Signer {
        Signer {
            user: "alice".parse().expect("a user"),
            host: LAPTOP,
        }
    }

    /// Returns the canonical declaration, in which `laptop` has the user `alice`.
    fn peopled() -> Declaration {
        let mut declaration = declaration();
        let laptop = declaration.hosts.get_mut(&LAPTOP).expect("the laptop");
        laptop.users = BTreeSet::from([alice().user]);
        declaration
    }

    #[test]
    fn a_declaration_opens_if_the_locket_or_a_host_with_its_user_signed_it() {
        let (locket, before) = (canonical(), peopled());
        let next = Declaration {
            serial: before.serial + 1,
            ..declaration()
        };
        let draft = || Signed::draft(&next, None);
        let signed = |signer: Option<Signer>, seed: &Seed<identity::Host>| Signed {
            envelope: draft().envelope.sign(signer, seed),
            body: draft().body,
        };
        let opened = |signed: &Signed, before| signed.open(&locket.id(), before);
        let laptop = locket.child(&LAPTOP);

        let sealed = Envelope::seal(&next, &locket);
        for before in [None, Some(&before)] {
            assert_eq!(opened(&sealed, before).expect("it opens"), next);
        }
        let other = Envelope::seal(&next, &crate::test::root(1).child(&LOCKET));
        assert_matches!(opened(&other, Some(&before)), Err(Unopened::Signature(_)));

        let deployed = signed(Some(alice()), &laptop);
        assert_eq!(opened(&deployed, Some(&before)).expect("it opens"), next);
        assert_matches!(opened(&deployed, None), Err(Unopened::Unsigned));
        assert_matches!(opened(&deployed, Some(&next)), Err(Unopened::Signer(_)));
        for forged in [
            signed(Some(alice()), &locket.child(&CLOUD)),
            signed(None, &laptop),
        ] {
            let opened = opened(&forged, Some(&before));
            assert_matches!(opened, Err(Unopened::Signature(_)));
        }
    }

    #[test]
    fn a_body_opens_only_as_its_envelope_says() {
        let locket = canonical();
        let sealed = |edit: fn(&mut Signed)| {
            let mut draft = Signed::draft(&declaration(), None);
            edit(&mut draft);
            Signed {
                envelope: draft.envelope.sign(None, &locket),
                body: draft.body,
            }
        };
        let opened = |signed: Signed| signed.open(&locket.id(), None);
        assert_eq!(opened(sealed(|_| {})).expect("it opens"), declaration());
        assert_matches!(
            opened(sealed(|signed| signed.body.push(0))),
            Err(Unopened::Digest)
        );
        assert_matches!(
            opened(sealed(|signed| signed.envelope.serial += 1)),
            Err(Unopened::Mismatch)
        );
        let unread = opened(sealed(|signed| signed.envelope.format += 1));
        assert_matches!(unread, Err(Unopened::Format(format)) if format == FORMAT + 1);
    }

    #[test]
    fn declarations_have_one_order_by_serial_and_then_by_digest() {
        let envelope = |serial: u64, digest: u8| Envelope {
            serial,
            digest: vec![digest; 32],
            ..Signed::draft(&declaration(), None).envelope
        };
        let ordered = [
            envelope(1, 9),
            envelope(2, 1),
            envelope(2, 2),
            envelope(3, 0),
        ];
        for (index, one) in ordered.iter().enumerate() {
            for (other, two) in ordered.iter().enumerate() {
                assert_eq!(one.newer(two), index > other, "{index} and {other}");
            }
        }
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
            base: Some(vec![0xef; 32]),
            systems: BTreeMap::from([(CLOUD, system)]),
            format: 1,
            digest: vec![0xab; 32],
            signer: Some(alice()),
            signature: vec![0xcd; 64],
        };
        expect![[r#"
            ac020120efefefefefefefefefefefefefefefefefefefefefefefefefefefef
            efefefef0105636c6f7564322f6e69782f73746f72652f306330786731667034
            66387767326e667a33646e70357a376a6439646478306d2d73797374656d362f
            6e69782f73746f72652f30633078673166703466387767326e667a33646e7035
            7a376a6439646478306d2d73797374656d2e6472760120ababababababababab
            ababababababababababababababababababababababab0105616c696365066c
            6170746f7040cdcdcdcdcdcdcdcdcdcdcdcdcdcdcdcdcdcdcdcdcdcdcdcdcdcd
            cdcdcdcdcdcdcdcdcdcdcdcdcdcdcdcdcdcdcdcdcdcdcdcdcdcdcdcdcdcdcdcd
            cdcdcdcdcdcd"#]]
        .assert_eq(&hex(&crate::encode(&envelope)));
        expect![[r#"
            6c6f636b657420323032362d31322d323220656e76656c6f7065ac020120efef
            efefefefefefefefefefefefefefefefefefefefefefefefefefefefefef0105
            636c6f7564322f6e69782f73746f72652f30633078673166703466387767326e
            667a33646e70357a376a6439646478306d2d73797374656d362f6e69782f7374
            6f72652f30633078673166703466387767326e667a33646e70357a376a643964
            6478306d2d73797374656d2e6472760120ababababababababababababababab
            ababababababababababababababababab0105616c696365066c6170746f70"#]]
        .assert_eq(&hex(&envelope.message()));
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
    fn a_component_calls_from_its_host_what_its_world_imports_of_what_exports_it() {
        let read = &interface::database::READ;
        let calls = |declaration: &Declaration, component: Name, host: Name, target: &Name| {
            let caller = Caller::Component(Placement { component, host });
            declaration.admits(&caller, target, read)
        };
        let lacks = Err(Refused::Unimported(read.clone()));
        assert_eq!(calls(&declaration(), SITE, CLOUD, &DATABASE), lacks);
        let mut declaration = declaration();
        let site = declaration.components.get_mut(&SITE).expect("the app");
        site.instance.world.imports.push(read.clone());
        assert_eq!(calls(&declaration, SITE, CLOUD, &DATABASE), Ok(()));
        let refused = calls(&declaration, SITE, CLOUD, &KERNEL);
        assert_matches!(refused, Err(Refused::Unexported { target, .. }) if target == KERNEL);
        let absent = Name::from_static("absent");
        for (component, host) in [(SITE, LAPTOP), (absent, CLOUD)] {
            let refused = calls(&declaration, component, host, &DATABASE);
            assert_eq!(refused, Err(Refused::Unplaced));
        }
    }

    #[test]
    fn a_user_calls_what_is_exported_from_a_host_that_has_them() {
        let mut declaration = declaration();
        let user = |name: &str| name.parse::<UserName>().expect("a user");
        let laptop = declaration.hosts.get_mut(&LAPTOP).expect("the laptop");
        laptop.users = BTreeSet::from([user("alice")]);
        let calls = |name: &str, host: Name, target: &Name| {
            let caller = Caller::User {
                user: user(name),
                host,
            };
            declaration.admits(&caller, target, &interface::database::READ)
        };
        assert_eq!(calls("alice", LAPTOP, &DATABASE), Ok(()));
        let refused = calls("alice", LAPTOP, &KERNEL);
        assert_matches!(refused, Err(Refused::Unexported { .. }));
        for (name, host) in [("bob", LAPTOP), ("root", LAPTOP), ("alice", CLOUD)] {
            let refused = calls(name, host.clone(), &DATABASE);
            assert_matches!(refused, Err(Refused::User { .. }), "{name}@{host}");
        }
    }

    #[test]
    fn a_topic_is_its_components_and_those_of_locket_are_lockets_components() {
        let mut declaration = declaration();
        let notes = TopicName::from_static("site.notes.v1");
        let orders = TopicName::from_static("shop.orders.v1");
        let site = declaration.components.get_mut(&SITE).expect("the app");
        let topics = [notes.clone(), Status::TOPIC];
        site.topics = topics.map(|topic| (topic, Retention::Forever)).into();
        let owns = |component: Name, topic: &TopicName| {
            let host = CLOUD;
            let caller = Caller::Component(Placement { component, host });
            declaration.owns(&caller, topic)
        };
        assert!(owns(SITE, &notes));
        assert!(!owns(SITE, &orders));
        assert!(!owns(SITE, &Status::TOPIC));
        for lockets in [PROXY, KERNEL] {
            assert!(owns(lockets.clone(), &Status::TOPIC));
            assert!(!owns(lockets, &notes));
        }
        assert!(!owns(name("absent"), &Status::TOPIC));
        assert_eq!(declaration.topics().get(&notes), Some(&Retention::Forever));
    }

    #[test]
    fn whoever_holds_the_lockets_key_logs_in_and_declares_and_calls_nothing_else() {
        let declaration = declaration();
        let admits = |target: Name, interface: Interface| {
            let admitted = declaration.admits(&Caller::Holder, &target, &interface);
            admitted.is_ok()
        };
        assert!(admits(UNSAFE, programs::LOGIN));
        assert!(admits(KERNEL, interface::kernel::HOST));
        for (target, interface) in [
            (DATABASE, interface::database::READ),
            (DATABASE, interface::database::WRITE),
            (KERNEL, interface::kernel::DEPLOY),
            (UNSAFE, programs::UNSAFE),
            (KERNEL, interface::key::SEAL),
            (SITE, HTTP_HANDLER),
        ] {
            assert!(!admits(target, interface.clone()), "{interface}");
        }
    }

    #[test]
    fn a_request_is_served_on_the_senders_host_first() {
        let mut declaration = declaration();
        let site = declaration.components.get_mut(&SITE).expect("the app");
        site.hosts = vec![LAPTOP, CLOUD];
        let elsewhere = Name::from_static("elsewhere");
        assert_eq!(declaration.host(&SITE, &LAPTOP), Some(&LAPTOP));
        assert_eq!(declaration.host(&SITE, &GUEST), Some(&LAPTOP));
        assert_eq!(declaration.host(&SITE, &elsewhere), Some(&LAPTOP));
        let unplaced = Name::from_static("unplaced");
        assert_eq!(declaration.host(&unplaced, &GUEST), None);
    }

    #[test]
    fn each_build_is_listed_once() {
        let mut declaration = declaration();
        let site = declaration.components[&SITE].clone();
        declaration
            .components
            .insert(Name::from_static("mirror"), site);
        let builds: Vec<&Built> = declaration.builds().collect();
        let linux = |name: &str| built(name, Platform::Aarch64Linux);
        let expected = [
            &linux("system-cloud-1"),
            &linux("system-guest-1"),
            &built("system-laptop-1", Platform::Aarch64Darwin),
            &linux("site"),
        ];
        assert_eq!(builds, expected);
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
            host: host.clone(),
        })
    }

    /// Returns the put of `value` as `key`, or the removal of `key` if `value` is `None`.
    fn put(key: Option<&str>, value: Option<Vec<u8>>) -> Put<()> {
        Put {
            key: key.map(str::to_owned),
            value,
            file: None,
            expected: None,
        }
    }

    #[test]
    fn a_topic_keyed_by_host_takes_the_keys_of_the_writers_host_alone() {
        let declaration = crate::test::declaration();
        let maker = |host: &Name| Key {
            host: host.clone(),
            maker: nix::BUILDER,
            thing: None,
        };
        let made = |host: &Name| Thing {
            key: maker(host),
            serial: declaration.serial,
            found: None,
            outputs: BTreeMap::new(),
            whose: Whose::Ours,
            stage: Stage::Settled,
        };
        for host in [CLOUD, GUEST, LAPTOP] {
            for key in [CLOUD, GUEST, LAPTOP] {
                let puts: [(TopicName, Put<()>); 4] = [
                    (
                        Status::TOPIC,
                        Put::set(&crate::test::status(&declaration, &key)),
                    ),
                    (Status::TOPIC, Put::delete::<Status>(&key)),
                    (Thing::TOPIC, Put::set(&made(&key))),
                    (Thing::TOPIC, Put::delete::<Thing>(&maker(&key))),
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

    #[test]
    fn a_certificate_is_written_from_any_host() {
        let certificate = Put::<()>::set(&Certificate {
            name: crate::test::HOSTNAME,
            chain: String::new(),
        });
        for caller in [kernel(&CLOUD), kernel(&LAPTOP)] {
            let taken = takes(&caller, &Certificate::TOPIC, &certificate);
            assert!(taken, "{caller}");
        }
    }

    #[test]
    fn a_key_that_does_not_parse_as_its_events_is_written_by_no_host() {
        for (topic, key) in [
            (Status::TOPIC, "not a name"),
            (Thing::TOPIC, "cloud"),
            (Certificate::TOPIC, "Not a hostname"),
            (Envelope::TOPIC, "cloud"),
            (Envelope::TOPIC, ""),
        ] {
            assert!(
                !takes(&kernel(&CLOUD), &topic, &put(Some(key), None)),
                "`{key}` of `{topic}`"
            );
        }
        assert!(takes(&kernel(&CLOUD), &Envelope::TOPIC, &put(None, None)));
    }

    #[test]
    fn a_put_whose_value_is_not_its_keys_event_is_written_by_nobody() {
        let declaration = crate::test::declaration();
        let guest = crate::encode(&crate::test::status(&declaration, &GUEST));
        let Signed { envelope, .. } = Envelope::seal(&declaration, &canonical());
        let envelope = crate::encode(&envelope);
        let kernel = kernel(&GUEST);
        let honest = put(Some("guest"), Some(guest.clone()));
        assert!(takes(&kernel, &Status::TOPIC, &honest));
        for (topic, refused) in [
            (Status::TOPIC, put(Some("cloud"), Some(guest.clone()))),
            (Status::TOPIC, put(Some("guest"), Some(vec![0xff]))),
            (Status::TOPIC, put(Some("guest"), Some(envelope.clone()))),
            (Envelope::TOPIC, put(Some("guest"), Some(envelope.clone()))),
        ] {
            let taken = takes(&kernel, &topic, &refused);
            assert!(!taken, "`{:?}` of `{topic}`", refused.key);
        }
        let published = put(None, Some(envelope));
        assert!(takes(&kernel, &Envelope::TOPIC, &published));
    }

    #[test]
    fn a_component_writes_any_key_of_a_topic_not_lockets() {
        let notes = TopicName::from_static("site.notes.v1");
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

    #[test]
    fn a_host_opens_each_secret_with_its_own_seed_and_its_share_of_the_files_key() {
        let root = crate::test::root(0);
        let seed = root.child(&LOCKET).child(&CLOUD);
        let share = &crate::test::declaration().hosts[&CLOUD].key;
        let path = "accounts/cloudflare/token.secret";
        let file = Secret::File {
            path: path.to_owned(),
            sealed: root.files_key().seal(path, b"re_123").encode(),
        };
        let sealed = Secret::Sealed(Item::seal(&seed, &SITE, "item", b"alone"));
        let password = seed.password("backups");
        let key = root.files_key().private_key("acme");
        for (secret, value) in [
            (file, b"re_123".as_slice()),
            (sealed, b"alone"),
            (Secret::Password("backups".to_owned()), password.as_bytes()),
            (Secret::Key("acme".to_owned()), key.as_bytes()),
        ] {
            let opened = secret.open(&seed, share, &SITE, "item");
            assert_eq!(*opened.expect("it opens"), value);
        }
    }

    /// Returns the declaration of the locket `home` with `serial` and no other contents.
    fn empty(serial: u64) -> Declaration {
        Declaration {
            locket: name("home"),
            serial,
            hosts: BTreeMap::new(),
            database: name("home"),
            builder: crate::test::declaration().builder,
            edge: None,
            accounts: BTreeMap::new(),
            components: BTreeMap::new(),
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
            let signed = Envelope::seal(&declaration, &seed);
            let id = seed.id();
            prop_assert_eq!(signed.open(&id, None).expect("it opens"), declaration);
            prop_assert!(matches!(signed.open(&other.id(), None), Err(Unopened::Signature(_))));
            let envelope = signed.envelope.clone();
            let unprefixed = seed.sign(&envelope.message()[ENVELOPE.len()..]).to_bytes().to_vec();
            let forged = [
                Envelope { serial: elsewhere, ..envelope.clone() },
                Envelope { base: Some(vec![0; 32]), ..envelope.clone() },
                Envelope { signature: unprefixed, ..envelope.clone() },
                Envelope { signature: envelope.signature[1..].to_vec(), ..envelope },
            ];
            for envelope in forged {
                let forged = Signed { envelope, body: signed.body.clone() };
                prop_assert!(matches!(forged.open(&id, None), Err(Unopened::Signature(_))));
            }
        }
    }

    /// Each format with the structural hash of the declaration's shape in it, from format 1. A
    /// changed shape is a new format: `FORMAT` is raised and its entry added, and no entry
    /// changes.
    const SHAPES: [(u32, &str); 1] = [(1, "d42816c633554fba")];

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
            Envelope b93a32c69dd0cc80
            System 041a81326827d4dc
            Declaration d42816c633554fba
            Host c935fa3b052aa5c1
            Platform 4ca45adfd164c8cd
            Machine 317b7ea56b40e7be
            Ports 74f31a34ee88ce01
            Image eaea7755a2cabb1d
            Component 05ef9f24a7b3640c
            Instance 8c0b801005bcf71a
            Source 7b97a36c0cd0e7c5
            World 8f906a1f47187c91
            Item 632e61cb593ae868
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
            Ports,
            Image,
            Component,
            Instance,
            Source,
            World,
            Item,
            Forward,
            Tls,
        ));
    }
}
