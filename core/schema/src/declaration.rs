//! The configuration of the whole system, signed.
//!
//! A [`Declaration`] is the locket's files and the worlds of its components, evaluated and built.
//! It is the body of an [`Envelope`]. The layout of the envelope never changes, so that a kernel of
//! any version verifies it and learns its host's system. The body is what one release says to
//! itself ([`format()`]): a host whose newest declaration another release made installs the system
//! of the envelope, whose kernel runs it.
//!
//! The locket's key signs a locket's first declaration, and each that makes a host; the host that a
//! user deploys from signs any other ([`Signer`]). A component may call what its [`World`] imports,
//! of a component whose world exports it.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::path::Path;
use std::str::FromStr;

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use identity::{FilesKey, Format as _, Id, Level, Locket, Sealed, Seed, Signature};
use postcard_schema::Schema;
use serde::{Deserialize, Serialize};
use zeroize::Zeroizing;

use crate::database::{Hash, Put};
use crate::interface::programs;
use crate::resource::Key;
use crate::{
    Caller, Event, Hostname, Interface, Name, ParseError, Placement, Result, Retention, TopicName,
    UserName, interface, nix,
};

/// Returns the `format` of the declarations that the release in `directory` makes and runs, which
/// nix computes from the release's sources, or 0 for a release that nix did not build.
#[must_use]
pub fn format(directory: &Path) -> u32 {
    let format = std::fs::read_to_string(directory.join("format"));
    format
        .ok()
        .and_then(|it| it.trim().parse().ok())
        .unwrap_or(0)
}

/// What every version of locket reads of a declaration.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Schema)]
#[cfg_attr(any(test, feature = "test-utils"), derive(proptest_derive::Arbitrary))]
pub struct Envelope {
    pub serial: u64,
    /// The digest of the declaration it was made from.
    pub base: Option<Vec<u8>>,
    pub systems: BTreeMap<Name, System>,
    /// The format of the body ([`format()`]).
    pub format: u32,
    /// The BLAKE3 hash of the body, 32 bytes.
    pub digest: Vec<u8>,
    /// Who deployed it, whose host signed it, or `None` if the locket's key signed it.
    pub signer: Option<Signer>,
    pub signature: Vec<u8>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Schema)]
#[cfg_attr(any(test, feature = "test-utils"), derive(proptest_derive::Arbitrary))]
pub struct Signer {
    pub user: UserName,
    pub host: Name,
}

impl fmt::Display for Signer {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}@{}", self.user, self.host)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize, Schema)]
#[cfg_attr(any(test, feature = "test-utils"), derive(proptest_derive::Arbitrary))]
pub struct System {
    pub path: nix::StorePath,
    pub derivation: nix::StorePath,
}

/// Begins every message that is signed for an envelope, so that the signature is valid for no other
/// message.
const ENVELOPE: &[u8] = b"locket 2026-12-22 envelope";

impl From<&Built> for System {
    fn from(built: &Built) -> System {
        System {
            path: built.path.clone(),
            derivation: built.derivation.path.clone(),
        }
    }
}

#[derive(Debug, thiserror::Error)]
pub enum Unopened {
    #[error("the declaration's signature is not valid")]
    Signature(#[source] identity::Error),
    #[error("the declaration is signed for a user who may not deploy")]
    Signer(#[source] Refused),
    #[error("the locket's key did not sign the declaration")]
    Unsigned,
    #[error("body does not match the envelope's digest")]
    Digest,
    #[error("body is not a declaration of this release of locket")]
    Decode(#[source] postcard::Error),
    #[error("declaration does not match its envelope")]
    Mismatch,
}

/// A declaration as it is signed, stored and handed over: the body is its encoding.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Schema)]
pub struct Signed {
    pub envelope: Envelope,
    pub body: Vec<u8>,
}

impl Signed {
    /// Returns `declaration`, made from that of `base` by the release of `format`, and not signed.
    #[must_use]
    pub fn draft(declaration: &Declaration, base: Option<&Envelope>, format: u32) -> Signed {
        let body = crate::encode(declaration);
        let envelope = Envelope {
            serial: declaration.serial,
            base: base.map(|base| base.digest.clone()),
            systems: declaration.systems(),
            format,
            digest: Hash::of(&body).0.to_vec(),
            signer: None,
            signature: Vec::new(),
        };
        Signed { envelope, body }
    }

    /// Returns the declaration, whoever signed it.
    pub fn read(&self) -> Result<Declaration, Unopened> {
        let Signed { envelope, body } = self;
        if Hash::of(body).0[..] != envelope.digest[..] {
            return Err(Unopened::Digest);
        }
        let declaration: Declaration = crate::decode(body).map_err(Unopened::Decode)?;
        if declaration.serial != envelope.serial || declaration.systems() != envelope.systems {
            return Err(Unopened::Mismatch);
        }
        Ok(declaration)
    }

    /// Returns the declaration if its signer may sign it ([`Envelope::verify`]).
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
    /// Returns `declaration` signed by `locket`.
    #[cfg(any(test, feature = "test-utils"))]
    #[must_use]
    pub fn seal(declaration: &Declaration, locket: &Seed<Locket>) -> Signed {
        let Signed { envelope, body } = Signed::draft(declaration, None, 0);
        let envelope = envelope.sign(None, locket);
        Signed { envelope, body }
    }

    /// Returns the envelope signed by `seed`: that of the host of `signer`, or the locket's.
    #[must_use]
    pub fn sign<L: Level>(mut self, signer: Option<Signer>, seed: &Seed<L>) -> Envelope {
        self.signer = signer;
        self.signature = seed.sign(&self.message()).to_bytes().to_vec();
        self
    }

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

    /// Checks the signature: that of the locket `locket`, or of a host that has the user who
    /// deployed it in `before`, the declaration that it follows.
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

    /// Returns whether the declaration is newer than that of `other`. Of two with one serial, every
    /// host takes the same one.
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

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Schema)]
pub struct Declaration {
    pub locket: Name,
    /// One above that of the declaration it was made from.
    pub serial: u64,
    pub hosts: BTreeMap<Name, Host>,
    pub database: Name,
    pub storage: Storage,
    pub builder: Builder,
    /// The host that the locket's hostnames point to.
    pub proxy: Option<Name>,
    /// The hostname of the locket's relay, which each host's endpoint uses beside iroh's, and which issues
    /// the tokens of the components. `None` for iroh's alone.
    pub relay: Option<Hostname>,
    /// What each provider makes: in each of its places, an account or a host, each resource by its name,
    /// with its settings as JSON, which only that provider reads.
    pub resources: BTreeMap<Name, BTreeMap<String, BTreeMap<String, String>>>,
    pub components: BTreeMap<Name, Component>,
    /// Each resource that whoever deployed it named as lost. A controller changes no other in a way
    /// that loses what cannot be made again.
    pub losing: BTreeSet<Key>,
}

/// Where the locket keeps its events, their files and its hosts' backups.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Schema)]
pub struct Storage {
    /// A bucket, `gs://<bucket>`, or a folder of the database's host, `file:///<folder>`.
    pub address: String,
    /// What the audience of a token that the bucket's provider exchanges for access begins with, before the
    /// name of the token's host. A folder has none.
    pub audience: Option<String>,
}

/// The host that builds the apps, and the system of each host of its own platform.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Schema)]
pub struct Builder {
    pub host: Name,
    /// The key that signs what it builds, named `<locket>-<host>`.
    pub key: nix::PublicKey,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Schema)]
pub struct Host {
    pub id: Id<identity::Host>,
    pub platform: Platform,
    pub system: Option<Built>,
    /// What the system boots, or `None` for a Mac's or where there is none.
    pub boots: Option<nix::Boots>,
    /// `locket.serve` of its modules: each public port of each hostname, and where it is forwarded.
    pub serve: BTreeMap<Hostname, BTreeMap<u16, Forward>>,
    pub users: BTreeSet<UserName>,
    /// The key of the locket's sealed files, sealed to the host ([`FilesKey::share`]).
    pub key: Vec<u8>,
    /// The public key, as a JWK, that verifies the tokens of the host's components.
    pub tokens: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Schema)]
pub struct Forward {
    /// The port on the host's loopback address.
    pub port: u16,
    pub tls: Tls,
    /// Whether the connection begins with a PROXY protocol version 2 header, with the client's
    /// address.
    pub proxy: bool,
}

#[derive(
    Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize, Schema,
)]
#[serde(rename_all = "lowercase")]
pub enum Tls {
    /// At the proxy, which forwards the plaintext.
    Terminate,
    /// At the host, which the proxy chooses by the ClientHello's server name.
    Passthrough,
    /// At the host, within a protocol such as SMTP: the proxy reads nothing.
    Raw,
}

impl fmt::Display for Tls {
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

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize, Schema)]
pub struct Built {
    pub path: nix::StorePath,
    pub derivation: nix::Derivation,
}

#[derive(
    Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize, Schema,
)]
pub enum Platform {
    Aarch64Linux,
    X8664Linux,
    Aarch64Darwin,
}

impl Platform {
    pub const fn as_str(self) -> &'static str {
        match self {
            Platform::Aarch64Linux => "aarch64-linux",
            Platform::X8664Linux => "x86_64-linux",
            Platform::Aarch64Darwin => "aarch64-darwin",
        }
    }
}

impl fmt::Display for Platform {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl FromStr for Platform {
    type Err = ParseError;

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

/// The settings of the resource [`machine`], which a provider makes of an image and the host's credential.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Machine<S> {
    /// The ports open to any address.
    pub ports: Ports,
    pub image: Image,
    /// The provider's own options.
    pub settings: S,
}

/// The settings of the resource [`bucket`], which a provider makes with its folders.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Bucket<S> {
    /// The issuer of the hosts' tokens, an HTTPS URL.
    pub issuer: String,
    /// The JWK of the key that signs the tokens of each host's components.
    pub hosts: BTreeMap<Name, String>,
    /// The component that alone has each folder, as its tokens name it, such as `component:nixos@cloud`. The
    /// name of a folder ends with a `/`.
    pub folders: BTreeMap<String, String>,
    /// The provider's own options.
    pub settings: S,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, Schema)]
#[serde(deny_unknown_fields)]
pub struct Ports {
    pub tcp: BTreeSet<u16>,
    pub udp: BTreeSet<u16>,
}

impl Ports {
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.tcp.is_empty() && self.udp.is_empty()
    }
}

/// The disk image of a platform: a zstd frame of a raw GPT disk.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Schema)]
pub struct Image {
    pub url: String,
    /// Of the frame.
    pub digest: Digest,
}

/// A SHA-256 digest, written `sha256-<base64>`.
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

/// Returns the name of the resource that is the machine of `host`.
#[must_use]
pub fn machine(host: &Name) -> String {
    format!("machine {host}")
}

/// Returns the name of the resource that is the locket's bucket `name`.
#[must_use]
pub fn bucket(name: &str) -> String {
    format!("bucket {name}")
}

/// The name of the password of a host's backups.
pub const BACKUP: &str = "backup";

/// Returns the name of the item that is the credential of `host`, for the component that makes its
/// machine.
#[must_use]
pub fn credential(host: &Name) -> String {
    format!("credential {host}")
}

/// What each instance of a component is created from.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Schema)]
pub struct Instance {
    pub source: Source,
    pub world: World,
    /// Its environment.
    pub settings: BTreeMap<String, String>,
    /// The most memory of an instance, in bytes, or `None` for a native component.
    pub memory: Option<u64>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Schema)]
pub struct Component {
    pub instance: Instance,
    pub hosts: Vec<Name>,
    pub hostnames: Vec<Hostname>,
    /// The secrets that it opens through `locket:key`, by name.
    pub sealed: BTreeMap<String, Item>,
    /// Its own topics.
    pub topics: BTreeMap<TopicName, Retention>,
}

impl Component {
    pub fn runs_on(&self, host: &Name) -> bool {
        self.hosts.contains(host)
    }

    /// Returns the build of the component, if it is an app.
    pub fn built(&self) -> Option<&Built> {
        match &self.instance.source {
            Source::Store(built) => Some(built),
            Source::Native | Source::Release => None,
        }
    }
}

/// The name of a component's file in its directory.
pub const WASM: &str = "component.wasm";

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Schema)]
pub enum Source {
    /// Linked into the kernel ([`native`](crate::native)).
    Native,
    /// A part of the kernel's own release.
    Release,
    /// An app, in the host's store.
    Store(Built),
}

/// The interfaces that a component imports and exports.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, Schema)]
pub struct World {
    pub imports: Vec<Interface>,
    pub exports: Vec<Interface>,
}

impl World {
    /// Returns whether the world imports `interface`, or an earlier version that it serves.
    #[must_use]
    pub fn imports(&self, interface: &Interface) -> bool {
        (self.imports.iter()).any(|import| interface.serves(import))
    }

    /// Returns whether the world exports an interface that serves an import of `interface`.
    #[must_use]
    pub fn exports(&self, interface: &Interface) -> bool {
        (self.exports.iter()).any(|export| export.serves(interface))
    }

    /// Returns whether the component is `root` on its hosts: it runs any program.
    #[must_use]
    pub fn is_root(&self) -> bool {
        self.imports(&programs::UNSAFE)
    }
}

/// A secret of a component, by the host that it is for.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, Schema)]
pub struct Item(pub BTreeMap<Name, Secret>);

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Schema)]
pub enum Secret {
    File {
        /// Where the file is in the locket's directory, which an error names.
        path: String,
        /// An `identity::Sealed` under the files' key.
        sealed: Vec<u8>,
    },
    /// The private key of this name that the files' key derives.
    Key(String),
    /// The host's password of this name.
    Password(String),
    /// A value sealed to the host alone ([`Item::seal`]).
    Sealed(Vec<u8>),
}

impl Secret {
    /// Returns the secret, the item `item` of `component` on the host with the seed `host` and the
    /// [`Host::key`] `key`.
    pub fn open(
        &self,
        host: &Seed<identity::Host>,
        key: &[u8],
        component: &Name,
        item: &str,
    ) -> identity::Result<Zeroizing<Vec<u8>>> {
        let files = || FilesKey::shared(host, &Sealed::decode(key)?);
        match self {
            Secret::File { path: _, sealed } => files()?.open(&Sealed::decode(sealed)?),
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
    /// Returns `value` as a [`Secret::Sealed`].
    #[must_use]
    pub fn seal(
        host: &Seed<identity::Host>,
        component: &Name,
        item: &str,
        value: &[u8],
    ) -> Vec<u8> {
        host.seal(&associated(component, item), value).encode()
    }

    /// Returns the value of a [`Secret::Sealed`].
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

fn associated<'a>(component: &'a Name, item: &'a str) -> [&'a [u8]; 2] {
    [component.as_bytes(), item.as_bytes()]
}

impl Declaration {
    pub fn systems(&self) -> BTreeMap<Name, System> {
        let systems = self
            .hosts
            .iter()
            .filter_map(|(name, host)| Some((name.clone(), System::from(host.system.as_ref()?))));
        systems.collect()
    }

    /// Returns the audience of the tokens by which the components of `host` reach the storage, or `None`
    /// where that is a folder.
    #[must_use]
    pub fn audience(&self, host: &Name) -> Option<String> {
        let audience = self.storage.audience.as_ref()?;
        Some(format!("{audience}{host}"))
    }

    /// Returns whether `host` has a backup in the storage: a folder has that of its own host alone, which is
    /// the database's.
    #[must_use]
    pub fn backs_up(&self, host: &Name) -> bool {
        self.storage.audience.is_some() || *host == self.database
    }

    /// Returns the host that serves a request for `component` from the host `from`.
    pub fn host<'a>(&'a self, component: &Name, from: &'a Name) -> Option<&'a Name> {
        let component = self.components.get(component)?;
        let here = component.runs_on(from).then_some(from);
        here.or(component.hosts.first())
    }

    /// Returns each component that runs on `host`.
    pub fn runs(&self, host: &Name) -> impl Iterator<Item = (&Name, &Component)> {
        let components = self.components.iter();
        components.filter(move |(_, component)| component.runs_on(host))
    }

    /// Returns what `host` needs in its store: its system and its apps.
    pub fn holds(&self, host: &Name) -> impl Iterator<Item = &Built> {
        let system = self.hosts.get(host).and_then(|host| host.system.as_ref());
        let apps = self.runs(host);
        let apps = apps.filter_map(|(_, component)| component.built());
        system.into_iter().chain(apps)
    }

    /// Returns whether `host` builds its own system, as it is not of the builder's platform.
    pub fn builds_own(&self, host: &Name) -> bool {
        let platform = |host| self.hosts.get(host).map(|host: &Host| host.platform);
        platform(host) != platform(&self.builder.host)
    }

    /// Returns each build of the declaration, once.
    pub fn builds(&self) -> impl Iterator<Item = &Built> {
        let systems = self.hosts.values().filter_map(|host| host.system.as_ref());
        let apps = self.components.values().filter_map(Component::built);
        let mut seen = BTreeSet::new();
        systems
            .chain(apps)
            .filter(move |built| seen.insert(&built.path))
    }

    /// Returns whether the declaration is the locket's first, which nobody has deployed.
    #[must_use]
    pub fn undeployed(&self) -> bool {
        self.serial == 1
    }

    /// Returns the app that has the hostname `name`.
    #[must_use]
    pub fn app(&self, name: &str) -> Option<&Name> {
        let mut components = self.components.iter();
        let app = components.find(|(_, component)| {
            let mut hostnames = component.hostnames.iter();
            hostnames.any(|hostname| hostname.as_str().eq_ignore_ascii_case(name))
        });
        app.map(|(name, _)| name)
    }

    /// Returns each controller that `host` runs: each component of locket's that exports
    /// `locket:controller/look`.
    pub fn controllers<'a>(&'a self, host: &'a Name) -> impl Iterator<Item = &'a Name> {
        let looks = |component: &Component| {
            let world = &component.instance.world;
            component.built().is_none() && world.exports(&interface::controller::LOOK)
        };
        let runs = self.runs(host);
        runs.filter(move |(_, component)| looks(component))
            .map(|(name, _)| name)
    }

    /// Returns each topic with its retention: locket's own, and the components'.
    pub fn topics(&self) -> BTreeMap<TopicName, Retention> {
        let components = self.components.values();
        let defined = components.flat_map(|component| component.topics.clone());
        retention().into_iter().chain(defined).collect()
    }

    /// Checks a call by `caller` of `interface` of the component `target`.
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
                let placed = placed.filter(|placed| placed.runs_on(host));
                let placed = placed.ok_or(Refused::Unplaced)?;
                if !placed.instance.world.imports(interface) {
                    return Err(Refused::Unimported(interface.clone()));
                }
                self.exports(target, interface)
            }
            Caller::User { user, host } => {
                self.has(host, user)?;
                self.exports(target, interface)
            }
        }
    }

    fn exports(&self, target: &Name, interface: &Interface) -> Result<(), Refused> {
        let exporter = self.components.get(target);
        if exporter.is_some_and(|exporter| exporter.instance.world.exports(interface)) {
            return Ok(());
        }
        Err(Refused::Unexported {
            target: target.clone(),
            interface: interface.clone(),
        })
    }

    /// Returns whether `topic` is `caller`'s, which alone reads and writes it.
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
/// declaration it has.
pub fn held(interface: &Interface) -> bool {
    let held = [programs::LOGIN, interface::kernel::HOST];
    held.iter().any(|held| held.serves(interface))
}

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum Refused {
    #[error("`{host}` has no user `{user}`")]
    User { host: Name, user: UserName },
    #[error("the declaration does not place it there")]
    Unplaced,
    #[error("its world does not import `{0}`")]
    Unimported(Interface),
    #[error("the locket's key does not call `{0}`")]
    Unheld(Interface),
    #[error("`{target}` does not export `{interface}`")]
    Unexported { target: Name, interface: Interface },
}

/// The namespace of locket's own topics.
pub const NAMESPACE: &str = "locket";

const PERIOD: u64 = 30 * 24 * 60 * 60;

/// The lifetime of a certificate, in seconds.
const LIFETIME: u64 = 90 * 24 * 60 * 60;

struct Own {
    topic: TopicName,
    retention: Retention,
    /// Whether a host writes only the keys that are its name, or begin with it and `/`.
    hosted: bool,
    /// Whether a key parses as the event's, or `None` if the event has none.
    key: Option<fn(&str) -> bool>,
    /// Whether a value is the event of the key.
    event: fn(Option<&str>, &[u8]) -> bool,
}

impl Own {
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

    fn hosted<E: Event>(retention: Retention) -> Own
    where
        E::Key: FromStr + fmt::Display,
    {
        Own {
            hosted: true,
            ..Own::keyed::<E>(retention)
        }
    }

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

fn own() -> [Own; 7] {
    [
        Own::keyless::<Envelope>(Retention::Forever),
        Own::hosted::<crate::kernel::Status>(Retention::Compact),
        Own::keyed::<crate::certificate::Certificate>(Retention::Period(LIFETIME)),
        Own::keyed::<crate::service::Failure>(Retention::Period(PERIOD)),
        Own::hosted::<crate::resource::Resource>(Retention::Forever),
        Own::keyless::<crate::outage::Outage>(Retention::Period(PERIOD)),
        Own::hosted::<crate::backup::Backup>(Retention::Period(PERIOD)),
    ]
}

/// Returns each of locket's own topics.
pub fn retention() -> [(TopicName, Retention); 7] {
    own().map(|own| (own.topic, own.retention))
}

/// Returns whether `topic` takes `put` from `caller`, whose topic it is ([`Declaration::owns`]).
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

fn hosts(host: &Name, key: &str) -> bool {
    key.strip_prefix(host.as_str())
        .is_some_and(|rest| rest.is_empty() || rest.starts_with('/'))
}

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum Unexported {
    #[error("no component of `{host}` exports `{interface}`")]
    Absent { host: Name, interface: Interface },
    /// A request for the interface cannot tell which one is meant, and is sent to none.
    #[error("several components of `{host}` export `{interface}`: {}", .exporters.join(", "))]
    Several {
        host: Name,
        interface: Interface,
        exporters: Vec<Name>,
    },
}

/// Returns each component of `components` that answers `interface`: one of locket's, or an app
/// where none of locket's does.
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

/// Returns the one component of `components` that answers `interface`.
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

/// Returns the one component of `components` that answers `interface` on `host`.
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
    use crate::resource::{Key, Resource, Stage, Whose};
    use crate::test::names::{OTHER_USER, USER};
    use crate::test::{CLOUD, LAPTOP, LOCKET, SITE, VM, built};

    fn name(text: &str) -> Name {
        text.parse().expect("a name")
    }

    fn locket(seed: u8) -> Seed<Locket> {
        crate::test::root(seed.into()).child(&name("home"))
    }

    const PROXY: Name = Name::from_static("proxy");

    fn with_proxy() -> Declaration {
        let mut declaration = Declaration::default();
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
            hosts: vec![CLOUD, VM],
            hostnames: Vec::new(),
            ..site
        };
        declaration.components.insert(PROXY, proxy);
        declaration
    }

    fn canonical() -> Seed<Locket> {
        crate::test::root(0).child(&LOCKET)
    }

    fn signer() -> Signer {
        Signer {
            user: USER.parse().expect("a user"),
            host: LAPTOP,
        }
    }

    #[test]
    fn a_declaration_opens_if_the_locket_or_a_host_with_its_user_signed_it() {
        let (locket, before) = (canonical(), Declaration::default());
        // It no longer lists the user who signs it.
        let mut next = before.clone();
        next.serial += 1;
        next.hosts.values_mut().for_each(|host| host.users.clear());
        let draft = || Signed::draft(&next, None, 0);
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

        let deployed = signed(Some(signer()), &laptop);
        assert_eq!(opened(&deployed, Some(&before)).expect("it opens"), next);
        assert_matches!(opened(&deployed, None), Err(Unopened::Unsigned));
        assert_matches!(opened(&deployed, Some(&next)), Err(Unopened::Signer(_)));
        for forged in [
            signed(Some(signer()), &locket.child(&CLOUD)),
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
            let mut draft = Signed::draft(&with_proxy(), None, 0);
            edit(&mut draft);
            Signed {
                envelope: draft.envelope.sign(None, &locket),
                body: draft.body,
            }
        };
        let opened = |signed: Signed| signed.open(&locket.id(), None);
        assert_eq!(opened(sealed(|_| {})).expect("it opens"), with_proxy());
        assert_matches!(
            opened(sealed(|signed| signed.body.push(0))),
            Err(Unopened::Digest)
        );
        assert_matches!(
            opened(sealed(|signed| signed.envelope.serial += 1)),
            Err(Unopened::Mismatch)
        );
        // The shape of another release's: with a field that this one's does not have.
        let longer = opened(sealed(|signed| {
            signed.body.push(0);
            signed.envelope.digest = Hash::of(&signed.body).0.to_vec();
        }));
        assert_matches!(longer, Err(Unopened::Decode(_)));
    }

    #[test]
    fn declarations_have_one_order_by_serial_and_then_by_digest() {
        let envelope = |serial: u64, digest: u8| Envelope {
            serial,
            digest: vec![digest; 32],
            ..Signed::draft(&with_proxy(), None, 0).envelope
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
            signer: Some(signer()),
            signature: vec![0xcd; 64],
        };
        expect![[r#"
            ac020120efefefefefefefefefefefefefefefefefefefefefefefefefefefef
            efefefef0105636c6f7564322f6e69782f73746f72652f306330786731667034
            66387767326e667a33646e70357a376a6439646478306d2d73797374656d362f
            6e69782f73746f72652f30633078673166703466387767326e667a33646e7035
            7a376a6439646478306d2d73797374656d2e6472760120ababababababababab
            ababababababababababababababababababababababab010475736572066c61
            70746f7040cdcdcdcdcdcdcdcdcdcdcdcdcdcdcdcdcdcdcdcdcdcdcdcdcdcdcd
            cdcdcdcdcdcdcdcdcdcdcdcdcdcdcdcdcdcdcdcdcdcdcdcdcdcdcdcdcdcdcdcd
            cdcdcdcdcd"#]]
        .assert_eq(&hex(&crate::encode(&envelope)));
        expect![[r#"
            6c6f636b657420323032362d31322d323220656e76656c6f7065ac020120efef
            efefefefefefefefefefefefefefefefefefefefefefefefefefefefefef0105
            636c6f7564322f6e69782f73746f72652f30633078673166703466387767326e
            667a33646e70357a376a6439646478306d2d73797374656d362f6e69782f7374
            6f72652f30633078673166703466387767326e667a33646e70357a376a643964
            6478306d2d73797374656d2e6472760120ababababababababababababababab
            ababababababababababababababababab010475736572066c6170746f70"#]]
        .assert_eq(&hex(&envelope.message()));
    }

    #[test]
    fn a_hosts_exporter_of_an_interface_is_its_one_component_that_exports_it() {
        let greeter = &Interface::from_static("test:greeter/greeter@1.0.0");
        let mut declaration = with_proxy();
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
        assert_eq!(calls(&with_proxy(), SITE, CLOUD, &DATABASE), lacks);
        let mut declaration = with_proxy();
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
        let declaration = Declaration::default();
        let calls = |name: &str, host: Name, target: &Name| {
            let caller = Caller::User {
                user: name.parse().expect("a user"),
                host,
            };
            declaration.admits(&caller, target, &interface::database::READ)
        };
        assert_eq!(calls(USER, LAPTOP, &DATABASE), Ok(()));
        let refused = calls(USER, LAPTOP, &KERNEL);
        assert_matches!(refused, Err(Refused::Unexported { .. }));
        for (name, host) in [(OTHER_USER, LAPTOP), ("root", LAPTOP), (USER, CLOUD)] {
            let refused = calls(name, host.clone(), &DATABASE);
            assert_matches!(refused, Err(Refused::User { .. }), "{name}@{host}");
        }
    }

    #[test]
    fn a_topic_is_its_components_and_those_of_locket_are_lockets_components() {
        let mut declaration = with_proxy();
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
        let declaration = with_proxy();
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
        let mut declaration = with_proxy();
        let site = declaration.components.get_mut(&SITE).expect("the app");
        site.hosts = vec![LAPTOP, CLOUD];
        let elsewhere = Name::from_static("elsewhere");
        assert_eq!(declaration.host(&SITE, &LAPTOP), Some(&LAPTOP));
        assert_eq!(declaration.host(&SITE, &VM), Some(&LAPTOP));
        assert_eq!(declaration.host(&SITE, &elsewhere), Some(&LAPTOP));
        let unplaced = Name::from_static("unplaced");
        assert_eq!(declaration.host(&unplaced, &VM), None);
    }

    #[test]
    fn each_build_is_listed_once() {
        let mut declaration = with_proxy();
        let site = declaration.components[&SITE].clone();
        declaration
            .components
            .insert(Name::from_static("mirror"), site);
        let builds: Vec<&Built> = declaration.builds().collect();
        let linux = |name: &str| built(name, Platform::Aarch64Linux);
        let expected = [
            &linux("system-cloud-1"),
            &built("system-laptop-1", Platform::Aarch64Darwin),
            &linux("system-vm-1"),
            &linux("site"),
        ];
        assert_eq!(builds, expected);
    }

    #[test]
    fn a_host_holds_its_system_and_its_apps() {
        let declaration = with_proxy();
        let holds: Vec<&Built> = declaration.holds(&CLOUD).collect();
        let linux = |name: &str| built(name, Platform::Aarch64Linux);
        assert_eq!(holds, [&linux("system-cloud-1"), &linux("site")]);
    }

    fn kernel(host: &Name) -> Caller {
        Caller::Component(Placement {
            component: KERNEL,
            host: host.clone(),
        })
    }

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
        let declaration = Declaration::default();
        let controller = |host: &Name| Key {
            host: host.clone(),
            controller: nix::BUILDER,
            resource: None,
        };
        let made = |host: &Name| Resource {
            key: controller(host),
            serial: declaration.serial,
            found: None,
            outputs: BTreeMap::new(),
            whose: Whose::Ours,
            stage: Stage::Settled,
        };
        for host in [CLOUD, VM, LAPTOP] {
            for key in [CLOUD, VM, LAPTOP] {
                let puts: [(TopicName, Put<()>); 4] = [
                    (
                        Status::TOPIC,
                        Put::set(&crate::test::status(&declaration, &key)),
                    ),
                    (Status::TOPIC, Put::delete::<Status>(&key)),
                    (Resource::TOPIC, Put::set(&made(&key))),
                    (Resource::TOPIC, Put::delete::<Resource>(&controller(&key))),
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
        for key in ["vm", "vm/", "vm/postgresql.service"] {
            assert!(hosts(&VM, key), "`{key}`");
        }
        for key in ["", "/", "gues", "vms", "vm-2/unit", "cloud/vm", "Guest"] {
            assert!(!hosts(&VM, key), "`{key}`");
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
            (Resource::TOPIC, "cloud"),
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
        let declaration = Declaration::default();
        let vm = crate::encode(&crate::test::status(&declaration, &VM));
        let Signed { envelope, .. } = Envelope::seal(&declaration, &canonical());
        let envelope = crate::encode(&envelope);
        let kernel = kernel(&VM);
        let honest = put(Some("vm"), Some(vm.clone()));
        assert!(takes(&kernel, &Status::TOPIC, &honest));
        for (topic, refused) in [
            (Status::TOPIC, put(Some("cloud"), Some(vm.clone()))),
            (Status::TOPIC, put(Some("vm"), Some(vec![0xff]))),
            (Status::TOPIC, put(Some("vm"), Some(envelope.clone()))),
            (Envelope::TOPIC, put(Some("vm"), Some(envelope.clone()))),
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
        assert!(takes(&kernel(&VM), &notes, &note));
    }

    #[test]
    fn a_user_writes_the_keys_of_their_host_alone() {
        let declaration = Declaration::default();
        let vm = crate::encode(&crate::test::status(&declaration, &VM));
        let status = put(Some("vm"), Some(vm));
        let root = |host: Name| Caller::User {
            user: "root".parse().expect("a user"),
            host,
        };
        assert!(takes(&root(VM), &Status::TOPIC, &status));
        assert!(!takes(&root(CLOUD), &Status::TOPIC, &status));
    }

    #[test]
    fn an_item_opens_only_for_its_host_component_and_name() {
        let (cloud, vm) = (canonical().child(&CLOUD), canonical().child(&VM));
        let nixos = name("nixos");
        let sealed = Item::seal(&cloud, &nixos, "token", b"re_123");
        let opened = Item::open(&cloud, &nixos, "token", &sealed);
        assert_eq!(*opened.expect("its host, component and name"), b"re_123");
        for (host, component, item) in [
            (&vm, &nixos, "token"),
            (&cloud, &SITE, "token"),
            (&cloud, &nixos, "key"),
        ] {
            let opened = Item::open(host, component, item, &sealed);
            assert_matches!(opened, Err(identity::Error::Open));
        }
    }

    #[test]
    fn a_host_opens_each_secret_with_its_own_seed_and_its_share_of_the_files_key() {
        let locket = crate::test::root(0).child(&LOCKET);
        let seed = locket.child(&CLOUD);
        let share = &Declaration::default().hosts[&CLOUD].key;
        let file = Secret::File {
            path: "accounts/cloudflare/token.secret".to_owned(),
            sealed: locket.files_key().seal(b"re_123").encode(),
        };
        let sealed = Secret::Sealed(Item::seal(&seed, &SITE, "item", b"alone"));
        let password = seed.password("backups");
        let key = locket.files_key().private_key("acme");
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

    fn empty(serial: u64) -> Declaration {
        Declaration {
            locket: name("home"),
            serial,
            hosts: BTreeMap::new(),
            database: name("home"),
            storage: Declaration::default().storage,
            builder: Declaration::default().builder,
            proxy: None,
            relay: None,
            resources: BTreeMap::new(),
            components: BTreeMap::new(),
            losing: BTreeSet::new(),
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

    #[test]
    fn schemas() {
        expect![[r#"
            Envelope b93a32c69dd0cc80
            System 041a81326827d4dc
            Declaration a69698127f77ec27
            Host 195a1537b52a4e90
            Platform 4ca45adfd164c8cd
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
