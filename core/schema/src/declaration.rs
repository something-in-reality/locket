//! The configuration of the whole system, signed.
//!
//! A [`Declaration`] is the locket's files and the worlds of its components, evaluated and built.
//! It is the body of an [`Envelope`], whose layout never changes. The body is JSON, and every release reads that of
//! every other ([`Declaration`]), so each host runs the newest, whichever release made it, and installs the next.
//!
//! The locket's key signs the declaration that a host starts with; the host that a user deploys from
//! signs any other ([`Signer`]). A component may call what its [`World`] imports, of a component whose
//! world exports it.

use std::collections::{BTreeMap, BTreeSet};
use std::convert::Infallible;
use std::fmt;
use std::path::Path;
use std::str::FromStr;

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use identity::{Id, Level, Locket, Seed, Signature};
use postcard_schema::Schema;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use serde_with::base64::Base64;
use serde_with::{DisplayFromStr, IfIsHumanReadable, MapSkipError, serde_as};

use crate::controller::Look;
use crate::database::Hash;
use crate::interface::programs;
use crate::native::KERNEL;
use crate::proxy::PROXY;
use crate::resource::Key;
use crate::{
    Caller, Event, Hostname, Interface, Name, ParseError, Placement, Request as _, Result,
    Retention, TopicName, UserName, interface, known, nix,
};

/// The format of an envelope whose body is a declaration's JSON.
const JSON: u32 = 1;

/// Returns the number of the release in `directory`, by which its command knows files that lock another one: nix
/// computes it from the release's sources. It is 0 for a release that nix did not build.
#[must_use]
pub fn format(directory: &Path) -> u32 {
    let format = std::fs::read_to_string(directory.join("format"));
    format
        .ok()
        .and_then(|it| it.trim().parse().ok())
        .unwrap_or(0)
}

/// What every version of locket reads of a declaration, before it knows who signed it. Whatever else a
/// release has to say is in the body.
#[serde_as]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Schema)]
#[cfg_attr(any(test, feature = "test-utils"), derive(proptest_derive::Arbitrary))]
pub struct Envelope {
    pub serial: u64,
    /// The digest of the declaration it was made from.
    #[serde_as(as = "Option<IfIsHumanReadable<Base64>>")]
    pub base: Option<Vec<u8>>,
    pub systems: BTreeMap<Name, System>,
    /// 1 where the body is a declaration's JSON, as every release since the first of them makes it.
    pub format: u32,
    /// The BLAKE3 hash of the body, 32 bytes.
    #[serde_as(as = "IfIsHumanReadable<Base64>")]
    pub digest: Vec<u8>,
    /// Who deployed it, whose host signed it, or `None` if the locket's key signed it.
    pub signer: Option<Signer>,
    /// An Ed25519 signature, 64 bytes. What a later release puts behind it, such as one of another kind, is
    /// passed over.
    #[serde_as(as = "IfIsHumanReadable<Base64>")]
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
const ENVELOPE: &[u8] = b"locket 2026-12-25 envelope";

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
    Decode(#[source] serde_json::Error),
    #[error("declaration does not match its envelope")]
    Mismatch,
}

/// A declaration as it is signed, stored and handed over: the body is its JSON, whose bytes nobody writes anew.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Schema)]
pub struct Signed {
    pub envelope: Envelope,
    pub body: Vec<u8>,
}

impl Signed {
    /// Returns `declaration`, made from that of `base`, and not signed.
    #[must_use]
    pub fn draft(declaration: &Declaration, base: Option<&Envelope>) -> Signed {
        let body = declaration.to_body();
        let envelope = Envelope {
            serial: declaration.serial,
            base: base.map(|base| base.digest.clone()),
            systems: declaration.systems(),
            format: JSON,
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
        let declaration = Declaration::from_body(body).map_err(Unopened::Decode)?;
        if declaration.serial != envelope.serial {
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
        let Signed { envelope, body } = Signed::draft(declaration, None);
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
        let signature = self.signature.first_chunk::<64>();
        let signature = signature.ok_or(Unopened::Signature(identity::Error::Signature))?;
        let (message, signature) = (self.message(), Signature::from_bytes(signature));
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
        self.order() > other.order()
    }

    #[must_use]
    pub fn order(&self) -> (u64, &[u8]) {
        (self.serial, &self.digest)
    }
}

impl Event for Envelope {
    const TOPIC: TopicName = TopicName::from_static("locket.declaration.v2");
    type Key = Infallible;

    fn key(&self) -> Option<Infallible> {
        None
    }
}

/// What the locket's files make. A release reads the declarations of others: it passes over a field that it
/// does not know, and a word that it does not know is as if nobody had said it (`known.rs`). So
/// a field that is missing never allows more than with it: a new field is optional, says what is allowed, and
/// limits no other.
///
/// But what a host needs to reach the next release refuses the whole declaration where it is not read: what
/// is said of a host or a component whose name is read, and the builder. Without it the host would settle for
/// what it has, or stop all that it runs, and stay behind for good.
#[serde_as]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Declaration {
    pub locket: Name,
    /// The age recipient of the locket's key, to which every file is sealed.
    #[serde(default)]
    pub recipient: String,
    /// One above that of the declaration it was made from.
    pub serial: u64,
    #[serde(deserialize_with = "known::named")]
    pub hosts: BTreeMap<Name, Host>,
    /// The host of the log. `None` for none.
    #[serde(default, deserialize_with = "known::one")]
    pub database: Option<Name>,
    #[serde(default, deserialize_with = "known::one")]
    pub storage: Option<Storage>,
    /// `None` where nobody builds, and so no host gets another system. One that is not read refuses the
    /// declaration, as a host needs it to reach its next system.
    #[serde(default)]
    pub builder: Option<Builder>,
    /// The host that the locket's hostnames point to.
    #[serde(default, deserialize_with = "known::one")]
    pub proxy: Option<Name>,
    /// The hostname of the locket's relay, which each host's endpoint uses beside iroh's. `None` for iroh's
    /// alone.
    #[serde(default, deserialize_with = "known::one")]
    pub relay: Option<Hostname>,
    /// What each provider makes.
    #[serde_as(as = "MapSkipError<_, _>")]
    #[serde(default)]
    pub resources: BTreeMap<Name, Made>,
    #[serde(deserialize_with = "known::named")]
    pub components: BTreeMap<Name, Component>,
    /// Each resource that whoever deployed it named as lost. A controller changes no other in a way
    /// that loses what cannot be made again.
    #[serde(default, deserialize_with = "known::list")]
    pub losing: BTreeSet<Key>,
}

/// The resources of each place of a provider, an account or a host, by name, with their settings.
pub type Places = BTreeMap<String, BTreeMap<String, Value>>;

/// What a provider makes, which only the version of the provider that it is written for reads: another one could take
/// a resource that is named otherwise now for one that is no longer wanted.
#[serde_as]
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Made {
    /// The version of the provider in the system of each of its hosts: the store path of its file.
    #[serde_as(as = "MapSkipError<_, _>")]
    #[serde(default)]
    pub versions: BTreeMap<Name, nix::StorePath>,
    #[serde(default)]
    pub places: Places,
}

/// Where the locket keeps its events, their files and its hosts' backups.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Storage {
    /// A bucket, `gs://<bucket>`, or a folder of the database's host, `file:///<folder>`.
    pub address: String,
}

impl Storage {
    /// The name of the bucket's key among the secrets of whatever opens the bucket: the database, and the component
    /// of the system of each host with a backup.
    pub const KEY: &str = "storage/key.json";

    /// Returns whether the storage is a folder, which only its own host reaches.
    #[must_use]
    pub fn is_folder(&self) -> bool {
        self.address.starts_with("file://")
    }
}

/// The host that builds the apps, and the system of each host of its own platform.
#[serde_as]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Builder {
    pub host: Name,
    /// The key that signs what it builds, named `<locket>-<host>`.
    #[serde_as(as = "DisplayFromStr")]
    pub key: nix::PublicKey,
}

#[serde_as]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Host {
    pub id: Id<identity::Host>,
    pub platform: Platform,
    /// `None` where the host has none yet, which a declaration says.
    #[serde(deserialize_with = "Option::deserialize")]
    pub system: Option<System>,
    /// What the system boots, or `None` for a Mac's or where there is none.
    #[serde(default, deserialize_with = "known::one")]
    pub boots: Option<nix::Boots>,
    /// `locket.serve` of its modules: each public port of each hostname, and where it is forwarded.
    #[serde_as(as = "MapSkipError<_, MapSkipError<DisplayFromStr, _>>")]
    #[serde(default)]
    pub serve: BTreeMap<Hostname, BTreeMap<u16, Forward>>,
    #[serde(deserialize_with = "known::list")]
    pub users: BTreeSet<UserName>,
    /// The age recipient of what only the host opens.
    #[serde(default)]
    pub recipient: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct Forward {
    /// The port on the host's loopback address.
    pub port: u16,
    pub tls: Tls,
    /// Whether the connection begins with a PROXY protocol version 2 header, with the client's
    /// address.
    #[serde(default)]
    pub proxy: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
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

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub enum Platform {
    #[serde(rename = "aarch64-linux")]
    Aarch64Linux,
    #[serde(rename = "x86_64-linux")]
    X8664Linux,
    #[serde(rename = "aarch64-darwin")]
    Aarch64Darwin,
    /// One that this release does not know, of a host that a newer one declares.
    #[serde(other)]
    Other,
}

impl Platform {
    pub const fn as_str(self) -> &'static str {
        match self {
            Platform::Aarch64Linux => "aarch64-linux",
            Platform::X8664Linux => "x86_64-linux",
            Platform::Aarch64Darwin => "aarch64-darwin",
            Platform::Other => "other",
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

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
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
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Image {
    pub url: String,
    /// Of the frame.
    pub digest: Digest,
}

/// A SHA-256 digest, written `sha256-<base64>`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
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

/// The name of the password of a host's backups, which the component that switches the host derives.
pub const BACKUP: &str = "backup";

/// Returns the name of the item that is the credential of `host`, for the component that makes its
/// machine.
#[must_use]
pub fn credential(host: &Name) -> String {
    format!("credential {host}")
}

/// What every host knows of a component: where it runs, and what it may call and answers. The rest is of the
/// systems of its hosts.
#[serde_as]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Component {
    pub world: World,
    #[serde(deserialize_with = "known::list")]
    pub hosts: Vec<Name>,
    #[serde(default, deserialize_with = "known::list")]
    pub hostnames: Vec<Hostname>,
    /// The secrets that it opens through `locket:key`, by name.
    #[serde_as(as = "MapSkipError<_, _>")]
    #[serde(default)]
    pub sealed: BTreeMap<String, Item>,
    /// The topics that it reads and writes: its own, which no other has, and those of locket's.
    #[serde_as(as = "MapSkipError<_, DisplayFromStr>")]
    #[serde(default)]
    pub topics: BTreeMap<TopicName, Retention>,
}

impl Component {
    pub fn runs_on(&self, host: &Name) -> bool {
        self.hosts.contains(host)
    }
}

/// The interfaces that a component imports and exports.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct World {
    #[serde(deserialize_with = "known::list")]
    pub imports: Vec<Interface>,
    #[serde(deserialize_with = "known::list")]
    pub exports: Vec<Interface>,
}

impl World {
    /// Returns whether the world imports `interface`, at this version or at one that is compatible with it.
    #[must_use]
    pub fn imports(&self, interface: &Interface) -> bool {
        (self.imports.iter()).any(|import| interface.serves(import) || import.serves(interface))
    }

    /// Returns whether the world exports an interface that serves an import of `interface`. One of WASI is
    /// imported at the version that the kernel has, which an app of an earlier compatible one serves too.
    #[must_use]
    pub fn exports(&self, interface: &Interface) -> bool {
        let earlier = |export| interface.namespace() == "wasi" && interface.serves(export);
        (self.exports.iter()).any(|export| export.serves(interface) || earlier(export))
    }

    /// Returns whether the component is `root` on its hosts: it runs any program.
    #[must_use]
    pub fn is_root(&self) -> bool {
        self.imports(&programs::UNSAFE)
    }

    /// Returns whether the component opens sockets on the network of its hosts.
    #[must_use]
    pub fn is_networked(&self) -> bool {
        self.imports(&interface::sockets::TYPES)
    }
}

/// A secret of a component, by the host that it is for: each an age file that names the component on
/// that host among its readers.
#[serde_as]
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Item(#[serde_as(as = "MapSkipError<_, Base64>")] pub BTreeMap<Name, Vec<u8>>);

impl Declaration {
    /// Returns the declaration as the body of an envelope.
    #[must_use]
    pub fn to_body(&self) -> Vec<u8> {
        serde_json::to_vec(self).expect("each key of a declaration is a text")
    }

    /// Returns the declaration whose body is `body`, as much of it as this release knows.
    pub fn from_body(body: &[u8]) -> Result<Declaration, serde_json::Error> {
        serde_json::from_slice(body)
    }

    pub fn systems(&self) -> BTreeMap<Name, System> {
        let systems = self
            .hosts
            .iter()
            .filter_map(|(name, host)| Some((name.clone(), host.system.clone()?)));
        systems.collect()
    }

    /// Returns whether `host` has a backup in the storage: a folder has that of its own host alone, which is
    /// the database's.
    #[must_use]
    pub fn backs_up(&self, host: &Name) -> bool {
        (self.storage.as_ref())
            .is_some_and(|storage| !storage.is_folder() || self.database.as_ref() == Some(host))
    }

    /// Returns each component that runs on `host`.
    pub fn runs(&self, host: &Name) -> impl Iterator<Item = (&Name, &Component)> {
        let components = self.components.iter();
        components.filter(move |(_, component)| component.runs_on(host))
    }

    /// Returns whether `host` builds its own system, as it is not of the builder's platform.
    pub fn builds_own(&self, host: &Name) -> bool {
        let platform = |host| self.hosts.get(host).map(|host: &Host| host.platform);
        platform(host) != self.builder.as_ref().and_then(|it| platform(&it.host))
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

    /// Returns each controller that `host` runs: each component that exports `locket:controller/look`.
    pub fn controllers<'a>(&'a self, host: &'a Name) -> impl Iterator<Item = &'a Name> {
        let runs = self.runs(host);
        runs.filter(|(_, component)| component.world.exports(&Look::INTERFACE))
            .map(|(name, _)| name)
    }

    /// Returns each topic with its retention: locket's own, and the components'.
    pub fn topics(&self) -> BTreeMap<TopicName, Retention> {
        let components = self.components.values();
        let defined = components.flat_map(|component| component.topics.clone());
        retention().into_iter().chain(defined).collect()
    }

    /// Returns whether `caller` reads and writes `topic`: a component does where it has it.
    #[must_use]
    pub fn owns(&self, caller: &Caller, topic: &TopicName) -> bool {
        let Caller::Component(Placement { component, .. }) = caller else {
            return true;
        };
        let component = self.components.get(component);
        component.is_some_and(|component| component.topics.contains_key(topic))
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

    /// Checks that `caller` is one for whom `interface` is, on `host`, beside what the worlds say of both.
    /// What makes the host's software do as it is told is for the host's own components and users alone.
    /// Whoever holds the locket's key is not asked about here: what they may call is [`held`].
    pub fn lets(&self, caller: &Caller, host: &Name, interface: &Interface) -> Result<(), Refused> {
        let is = |of: &[Interface]| of.iter().any(|own| own.eq_ignore_version(interface));
        let there = caller.host() == Some(host);
        let who = match caller {
            Caller::User { user, .. } if is(&[programs::LOGIN]) => {
                return self.has(host, user).map(drop);
            }
            _ if is(&[programs::LOGIN]) => "a user of the host",
            Caller::User { .. } if there && is(&[interface::kernel::DEPLOY]) => return Ok(()),
            _ if is(&[interface::kernel::DEPLOY]) => "a user from the host itself",
            Caller::Component(_) if there && is(&LOCAL) => return Ok(()),
            _ if is(&LOCAL) => "a component of the host itself",
            _ if !there && is(&[interface::key::OPEN]) => "whoever is on the host itself",
            _ => return Ok(()),
        };
        Err(Refused::Reserved {
            interface: interface.clone(),
            who,
        })
    }
}

/// What only a component of the same host calls: what runs programs as root, and what the kernel has of a
/// component.
const LOCAL: [Interface; 6] = [
    programs::UNSAFE,
    interface::controller::RESOURCES,
    interface::key::DERIVE,
    interface::filesystem::PREOPENS,
    interface::sockets::TYPES,
    interface::sockets::IP_NAME_LOOKUP,
];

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
    #[error("only {who} calls `{interface}`")]
    Reserved {
        interface: Interface,
        who: &'static str,
    },
}

/// The namespace of locket's own topics.
pub const NAMESPACE: &str = "locket";

/// The seconds for which locket's own topics keep what is no longer true.
pub const PERIOD: u64 = 30 * 24 * 60 * 60;

struct Own {
    topic: TopicName,
    retention: Retention,
    /// Whether a component writes a key, or an event without one. Nobody else writes it, so whoever reads an
    /// event has it from the one component that it is true of. What the event says is its reader's to judge:
    /// one of a later release may say what this one does not know.
    writes: fn(&Placement, Option<&str>) -> bool,
}

fn own() -> [Own; 6] {
    let own = |topic, retention, writes| Own {
        topic,
        retention,
        writes,
    };
    let period = Retention::Period(PERIOD);
    [
        own(Envelope::TOPIC, Retention::Forever, |by, key| {
            by.component == KERNEL && key.is_none()
        }),
        own(
            crate::kernel::Status::TOPIC,
            Retention::Period(0),
            |by, key| by.component == KERNEL && key == Some(by.host.as_str()),
        ),
        own(crate::certificate::Certificate::TOPIC, period, |by, key| {
            by.component == PROXY && key.is_some()
        }),
        own(crate::service::Failure::TOPIC, period, switches),
        own(
            crate::resource::Resource::TOPIC,
            Retention::Forever,
            |by, key| {
                let key = key.and_then(|key| key.parse::<Key>().ok());
                key.is_some_and(|key| (&key.host, &key.controller) == (&by.host, &by.component))
            },
        ),
        own(crate::backup::Backup::TOPIC, period, switches),
    ]
}

/// Returns whether `by` is the component that switches its host, and `key` is the host's name, or begins with it and
/// `/`.
fn switches(by: &Placement, key: Option<&str>) -> bool {
    let of_host = key.and_then(|key| key.strip_prefix(by.host.as_str()));
    [nix::NIXOS, nix::NIX_DARWIN].contains(&by.component)
        && of_host.is_some_and(|rest| rest.is_empty() || rest.starts_with('/'))
}

/// Returns each of locket's own topics.
pub fn retention() -> [(TopicName, Retention); 6] {
    own().map(|own| (own.topic, own.retention))
}

/// Returns whether `topic` takes an event of `key` from `caller`, whose topic it is ([`Declaration::owns`]).
/// A component that has one of locket's own reads it, and writes what is its own to say. Nobody writes one of
/// locket's that this release does not know.
pub fn takes(caller: &Caller, topic: &TopicName, key: Option<&str>) -> bool {
    if topic.namespace() != NAMESPACE {
        return true;
    }
    let own = own().into_iter().find(|own| own.topic == *topic);
    let by = caller.placement();
    own.zip(by).is_some_and(|(own, by)| (own.writes)(by, key))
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

/// Returns each component of `components` that exports `interface`.
pub fn exporters<'a>(
    components: impl IntoIterator<Item = (&'a Name, &'a Component)>,
    interface: &Interface,
) -> Vec<&'a Name> {
    let exporting = components.into_iter();
    let exporting = exporting.filter(|(_, component)| component.world.exports(interface));
    exporting.map(|(name, _)| name).collect()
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
    use crate::backup::Backup;
    use crate::certificate::Certificate;
    use crate::interface::http::HANDLER as HTTP_HANDLER;
    use crate::kernel::Status;
    use crate::resource::{Key, Resource};
    use crate::service::Failure;
    use crate::test::names::USER;
    use crate::test::{CLOUD, LAPTOP, LOCKET, SITE, VM};

    fn name(text: &str) -> Name {
        text.parse().expect("a name")
    }

    fn locket(seed: u8) -> Seed<Locket> {
        crate::test::root(seed.into()).child(&name("home"))
    }

    fn with_proxy() -> Declaration {
        let mut declaration = Declaration::default();
        let site = declaration.components[&SITE].clone();
        let proxy = Component {
            world: World {
                imports: vec![HTTP_HANDLER],
                exports: Vec::new(),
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
        // A later release may add a signature of another kind.
        let mut longer = sealed.clone();
        longer.envelope.signature.extend([0xff; 80]);
        assert_eq!(opened(&longer, None).expect("it opens"), next);
        longer.envelope.signature.truncate(63);
        assert_matches!(opened(&longer, None), Err(Unopened::Signature(_)));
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
            let mut draft = Signed::draft(&with_proxy(), None);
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
        // No JSON.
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
            ..Signed::draft(&with_proxy(), None).envelope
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
            6c6f636b657420323032362d31322d323520656e76656c6f7065ac020120efef
            efefefefefefefefefefefefefefefefefefefefefefefefefefefefefef0105
            636c6f7564322f6e69782f73746f72652f30633078673166703466387767326e
            667a33646e70357a376a6439646478306d2d73797374656d362f6e69782f7374
            6f72652f30633078673166703466387767326e667a33646e70357a376a643964
            6478306d2d73797374656d2e6472760120ababababababababababababababab
            ababababababababababababababababab010475736572066c6170746f70"#]]
        .assert_eq(&hex(&envelope.message()));
    }

    #[test]
    fn a_world_of_an_earlier_version_has_what_a_later_one_serves() {
        let interface = |text: &str| text.parse::<Interface>().expect("an interface");
        let world = World {
            imports: vec![interface("test:a/b@1.0.0")],
            exports: ["test:a/b@1.0.0", "wasi:http/handler@0.3.0"]
                .map(interface)
                .into(),
        };
        for (version, imports, exports) in [
            ("1.0.0", true, true),
            ("1.2.0", true, false),
            ("2.0.0", false, false),
        ] {
            let named = interface(&format!("test:a/b@{version}"));
            assert_eq!(world.imports(&named), imports, "{version}");
            assert_eq!(world.exports(&named), exports, "{version}");
        }
        assert!(world.exports(&interface("wasi:http/handler@0.3.2")));
        assert!(!world.exports(&interface("wasi:http/handler@0.4.0")));
    }

    #[test]
    fn a_hosts_exporter_of_an_interface_is_its_one_component_that_exports_it() {
        let greeter: &Interface = &"test:greeter/greeter@1.0.0".parse().expect("an interface");
        let mut declaration = with_proxy();
        let site = declaration
            .components
            .get_mut(&SITE)
            .expect("the app `site`");
        site.world.exports.push(greeter.clone());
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
    fn a_component_reads_and_writes_the_topics_that_it_has() {
        let mut declaration = with_proxy();
        let notes = TopicName::from_static("site.notes.v1");
        let site = declaration.components.get_mut(&SITE).expect("the app");
        site.topics.insert(notes.clone(), Retention::Forever);
        let owns = |component: Name, topic: &TopicName| {
            let host = CLOUD;
            let caller = Caller::Component(Placement { component, host });
            declaration.owns(&caller, topic)
        };
        assert!(owns(SITE, &notes));
        assert!(!owns(SITE, &Status::TOPIC));
        assert!(!owns(PROXY, &notes));
        assert!(owns(KERNEL, &Status::TOPIC));
        assert!(!owns(name("absent"), &Status::TOPIC));
        assert_eq!(declaration.topics().get(&notes), Some(&Retention::Forever));
    }

    #[test]
    fn a_host_does_as_its_own_components_and_users_tell_it_and_as_nobody_elses() {
        let mut declaration = Declaration::default();
        let laptop = declaration.hosts[&LAPTOP].users.clone();
        declaration.hosts.get_mut(&VM).expect("a host").users = laptop;
        let component = |host: &Name| kernel(host);
        let user = |host: &Name| Caller::User {
            user: USER.parse().expect("a user"),
            host: host.clone(),
        };
        let lets = |interface: Interface| {
            let callers = [component(&VM), component(&LAPTOP), user(&VM), user(&LAPTOP)];
            callers.map(|caller| declaration.lets(&caller, &VM, &interface).is_ok())
        };
        for interface in LOCAL {
            assert_eq!(lets(interface), [true, false, false, false]);
        }
        assert_eq!(lets(interface::kernel::DEPLOY), [false, false, true, false]);
        assert_eq!(lets(interface::key::OPEN), [true, false, true, false]);
        assert_eq!(lets(programs::LOGIN), [false, false, true, true]);
        assert_eq!(lets(HTTP_HANDLER), [true; 4]);
        let to = |host| declaration.lets(&user(&LAPTOP), host, &programs::LOGIN);
        assert_matches!(to(&CLOUD), Err(Refused::User { host, .. }) if host == CLOUD);
    }

    fn kernel(host: &Name) -> Caller {
        Caller::Component(Placement {
            component: KERNEL,
            host: host.clone(),
        })
    }

    #[test]
    fn a_topic_keyed_by_host_takes_the_keys_of_the_writers_host_alone() {
        for host in [CLOUD, VM, LAPTOP] {
            for key in [CLOUD, VM, LAPTOP] {
                let own = Key {
                    host: key.clone(),
                    controller: KERNEL,
                    resource: None,
                };
                for (topic, named) in [
                    (Status::TOPIC, key.to_string()),
                    (Resource::TOPIC, own.to_string()),
                ] {
                    let taken = takes(&kernel(&host), &topic, Some(&named));
                    assert_eq!(taken, host == key, "{host}: `{named}` of `{topic}`");
                }
            }
        }
    }

    #[test]
    fn each_event_of_lockets_own_is_written_by_the_component_whose_it_is() {
        let by = |component: &Name, host: &Name| {
            Caller::Component(Placement {
                component: component.clone(),
                host: host.clone(),
            })
        };
        let user = Caller::User {
            user: USER.parse().expect("a user"),
            host: VM,
        };
        let (proxy, nixos) = (by(&PROXY, &CLOUD), by(&nix::NIXOS, &VM));
        let provider = by(&name("dns"), &VM);
        let kernel = kernel(&VM);
        for (topic, key, writer) in [
            (Envelope::TOPIC, None, &kernel),
            (Status::TOPIC, Some("vm"), &kernel),
            (Certificate::TOPIC, Some("example.org"), &proxy),
            (Failure::TOPIC, Some("vm/postgresql.service"), &nixos),
            (Backup::TOPIC, Some("vm"), &nixos),
            (
                Resource::TOPIC,
                Some("vm/dns/example.org/record a"),
                &provider,
            ),
        ] {
            let writers = [&kernel, &proxy, &nixos, &provider, &user, &Caller::Holder];
            for caller in writers {
                let taken = takes(caller, &topic, key);
                assert_eq!(taken, caller == writer, "{caller}: `{topic}`");
            }
            let elsewhere = by(&writer.placement().expect("a component").component, &LAPTOP);
            // There is one proxy that orders, and one database that publishes what is deployed.
            let anywhere = [Certificate::TOPIC, Envelope::TOPIC].contains(&topic);
            let taken = takes(&elsewhere, &topic, key);
            assert_eq!(taken, anywhere, "{elsewhere}: `{topic}`");
        }
        for key in ["", "/", "gues", "vms", "vm-2/unit", "cloud/vm", "Guest"] {
            let taken = takes(&nixos, &Failure::TOPIC, Some(key));
            assert!(!taken, "`{key}`");
        }
    }

    #[test]
    fn a_key_that_no_event_has_and_a_topic_that_no_release_had_yet_are_written_by_nobody() {
        for (topic, key) in [
            (Status::TOPIC, None),
            (Status::TOPIC, Some("not a name")),
            (Resource::TOPIC, None),
            (Resource::TOPIC, Some("cloud")),
            (Envelope::TOPIC, Some("cloud")),
            (Envelope::TOPIC, Some("")),
            (TopicName::from_static("locket.status.v1"), Some("cloud")),
            (TopicName::from_static("locket.later.v1"), None),
        ] {
            let taken = takes(&kernel(&CLOUD), &topic, key);
            assert!(!taken, "`{key:?}` of `{topic}`");
        }
        assert!(takes(&kernel(&CLOUD), &Envelope::TOPIC, None));
    }

    #[test]
    fn a_component_writes_any_key_of_a_topic_not_lockets() {
        let notes = TopicName::from_static("site.notes.v1");
        assert!(takes(&kernel(&VM), &notes, Some("cloud")));
    }

    fn empty(serial: u64) -> Declaration {
        Declaration {
            locket: name("home"),
            recipient: String::new(),
            serial,
            hosts: BTreeMap::new(),
            database: None,
            storage: None,
            builder: None,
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
        "#]]
        .assert_eq(&schemas!(Envelope, System));
    }
}
