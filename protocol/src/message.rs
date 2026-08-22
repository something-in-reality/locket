//! The log's three messages as belmont reads them: domain values whose every
//! field is parsed, and the topic each of them binds.
//!
//! A record is carried on the log as protobuf bytes under a content type
//! naming the generated message. [`Payload`] ties the two together: a domain
//! type, the generated view of the wire it renders as, and the parse between
//! them. The generated view stays inside this crate, so nothing above it ever
//! holds a field the wire has not been read for.

use std::fmt;

use identity::EndpointId;

use crate::error::{Error, Result};
use crate::wire;
use crate::{Digest, Hash, Rev, StorePath};

/// `Build`'s domain: what one attempt of one generation came to.
pub mod build {
    use crate::error::{Error, Result};
    use crate::wire;

    /// What a build attempt came to.
    ///
    /// The wire carries proto3's mandatory zero and whatever a later belmont
    /// adds; this is what the workspace reads, and a record carrying anything
    /// else is a refusal. `Build.outcome` is declared `int32`, and this is the
    /// one reading of it.
    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    pub enum Outcome {
        /// nix built it.
        Built,
        /// nix ran and said no, or never ran.
        Failed,
    }

    impl TryFrom<i32> for Outcome {
        type Error = Error;

        /// # Errors
        ///
        /// [`Error::Value`] when the record carries any other outcome.
        fn try_from(value: i32) -> Result<Self> {
            match wire::build::Outcome::try_from(value) {
                Ok(wire::build::Outcome::Built) => Ok(Outcome::Built),
                Ok(wire::build::Outcome::Failed) => Ok(Outcome::Failed),
                Ok(wire::build::Outcome::Unspecified) | Err(_) => Err(Error::Value {
                    expected: "the build outcome `built` or `failed`",
                    found: value.to_string(),
                }),
            }
        }
    }

    impl From<Outcome> for i32 {
        fn from(outcome: Outcome) -> i32 {
            match outcome {
                Outcome::Built => wire::build::Outcome::Built,
                Outcome::Failed => wire::build::Outcome::Failed,
            }
            .into()
        }
    }
}

/// `Status`'s domain: what one host came to on the Deploy it was given.
pub mod status {
    use crate::error::{Error, Result};
    use crate::wire;

    /// What a host reports it came to.
    ///
    /// The wire carries proto3's mandatory zero and whatever a later belmont
    /// adds; this is what the workspace reads, and a record carrying anything
    /// else is a refusal. `Status.outcome` is declared `int32`, and this is
    /// the one reading of it.
    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    pub enum Outcome {
        /// The host is running the generation the Deploy names.
        Switched,
        /// The switch failed.
        Failed,
    }

    impl TryFrom<i32> for Outcome {
        type Error = Error;

        /// # Errors
        ///
        /// [`Error::Value`] when the record carries any other outcome.
        fn try_from(value: i32) -> Result<Self> {
            match wire::status::Outcome::try_from(value) {
                Ok(wire::status::Outcome::Switched) => Ok(Outcome::Switched),
                Ok(wire::status::Outcome::Failed) => Ok(Outcome::Failed),
                Ok(wire::status::Outcome::Unspecified) | Err(_) => Err(Error::Value {
                    expected: "the status outcome `switched` or `failed`",
                    found: value.to_string(),
                }),
            }
        }
    }

    impl From<Outcome> for i32 {
        fn from(outcome: Outcome) -> i32 {
            match outcome {
                Outcome::Switched => wire::status::Outcome::Switched,
                Outcome::Failed => wire::status::Outcome::Failed,
            }
            .into()
        }
    }
}

/// `Output`'s domain: one build's words, or the record that ends them.
pub mod output {
    /// What one output record carries.
    #[derive(Debug, Clone, PartialEq, Eq)]
    pub enum Kind {
        /// One line of the build's words.
        Line(super::Line),
        /// There are no more.
        End,
    }
}

/// The stream one line of a build's words came from.
///
/// The wire carries proto3's mandatory zero and whatever a later belmont adds;
/// this is what the workspace reads, and a record carrying anything else is a
/// refusal. `Line.stream` is declared `int32`, and this is the one reading of
/// it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Stream {
    /// The build's standard output.
    Stdout,
    /// The build's standard error.
    Stderr,
}

impl TryFrom<i32> for Stream {
    type Error = Error;

    /// # Errors
    ///
    /// [`Error::Value`] when the record carries any other stream.
    fn try_from(value: i32) -> Result<Self> {
        match wire::Stream::try_from(value) {
            Ok(wire::Stream::Stdout) => Ok(Stream::Stdout),
            Ok(wire::Stream::Stderr) => Ok(Stream::Stderr),
            Ok(wire::Stream::Unspecified) | Err(_) => Err(Error::Value {
                expected: "the stream `stdout` or `stderr`",
                found: value.to_string(),
            }),
        }
    }
}

impl From<Stream> for i32 {
    fn from(stream: Stream) -> i32 {
        match stream {
            Stream::Stdout => wire::Stream::Stdout,
            Stream::Stderr => wire::Stream::Stderr,
        }
        .into()
    }
}

/// A topic of the log: one ordered sequence, carrying one message type.
///
/// Closed, because the message types are: a topic belmont cannot spell is a
/// topic no reader could fold and no writer could reach.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Topic {
    /// The cluster's own facts in one order.
    Event,
    /// One store path of a built closure.
    PathInfo,
    /// One build's words.
    Output,
}

impl Topic {
    /// Returns the name the broker addresses this topic by.
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Topic::Event => "event",
            Topic::PathInfo => "path-info",
            Topic::Output => "output",
        }
    }
}

impl fmt::Display for Topic {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        // `pad`, not `write_str`, so width and alignment flags apply.
        f.pad(self.as_str())
    }
}

impl AsRef<str> for Topic {
    fn as_ref(&self) -> &str {
        self.as_str()
    }
}

/// A message the log carries: the topic that carries it, the generated view
/// of the bytes it travels as, and the parse from one to the other.
///
/// One topic carries one message type: a topic is a subscription, so
/// everything in it is downloaded by everyone who reads it. Message types that
/// need one order share a topic by sharing a sum, and [`Event`] is that sum.
///
/// [`Wire`](Payload::Wire) is prost's translation of the schema, where every
/// field is a public one prost never checked. It is this crate's alone: a
/// reader takes the parsed message or the refusal, and never the view in
/// between. The `From<&Self>` bound is the rendering every publish takes, and
/// [`parse`](Payload::parse) is the reading every fold takes, so the two
/// directions of one wire have one spelling each.
///
/// Sealed: the set of payloads is closed to extension from outside, so a
/// topic has exactly one message type in the whole workspace. Sealing does not
/// make `TOPIC` injective — two payloads could name one topic and compile —
/// but the implementor set being closed is what lets one test settle it.
pub trait Payload: Sized + sealed::Sealed {
    /// The topic that carries this message type.
    const TOPIC: Topic;

    /// The generated view of the bytes this message travels as.
    type Wire: prost::Message + prost::Name + Default + for<'a> From<&'a Self>;

    /// Returns the message `wire` carries.
    ///
    /// # Errors
    ///
    /// [`Error::Value`] when a field carries what this belmont does not read,
    /// and [`Error::Endpoint`] when one carries no public key.
    fn parse(wire: Self::Wire) -> Result<Self>;
}

mod sealed {
    pub trait Sealed {}
    impl Sealed for super::Event {}
    impl Sealed for super::PathInfo {}
    impl Sealed for super::Output {}
}

/// The cluster's own facts in one order.
///
/// A oneof cannot be top-level, so the wire wraps these five in an `Event`
/// message; here they are the sum itself.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Event {
    /// Remote main moved.
    Head(Head),
    /// One attempted build of one host's generation.
    Build(Build),
    /// A host's whole desired state at one revision.
    Deploy(Deploy),
    /// What a host reports it is actually running.
    Status(Status),
    /// This cluster's lock refused at a revision.
    Refusal(Refusal),
}

/// The cluster's own Head, Build, Deploy, Status and Refusal in one order.
impl Payload for Event {
    const TOPIC: Topic = Topic::Event;
    type Wire = wire::Event;

    fn parse(wire: wire::Event) -> Result<Self> {
        Ok(match wire.kind {
            Some(wire::event::Kind::Head(head)) => Event::Head(head.try_into()?),
            Some(wire::event::Kind::Build(build)) => Event::Build(build.try_into()?),
            Some(wire::event::Kind::Deploy(deploy)) => Event::Deploy(deploy.try_into()?),
            Some(wire::event::Kind::Status(status)) => Event::Status(status.try_into()?),
            Some(wire::event::Kind::Refusal(refusal)) => Event::Refusal(refusal.try_into()?),
            None => {
                return Err(Error::value(
                    "an event this belmont reads",
                    "one it predates",
                ));
            }
        })
    }
}

impl From<&Event> for wire::Event {
    fn from(event: &Event) -> Self {
        wire::Event {
            kind: Some(match event {
                Event::Head(head) => wire::event::Kind::Head(head.into()),
                Event::Build(build) => wire::event::Kind::Build(build.into()),
                Event::Deploy(deploy) => wire::event::Kind::Deploy(deploy.into()),
                Event::Status(status) => wire::event::Kind::Status(status.into()),
                Event::Refusal(refusal) => wire::event::Kind::Refusal(refusal.into()),
            }),
        }
    }
}

/// Remote main moved. The builder's observation, published on movement.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Head {
    /// The revision main is at.
    pub rev: Rev,
}

impl TryFrom<wire::Head> for Head {
    type Error = Error;

    fn try_from(head: wire::Head) -> Result<Self> {
        Ok(Head {
            rev: head.rev.parse()?,
        })
    }
}

impl From<&Head> for wire::Head {
    fn from(head: &Head) -> Self {
        wire::Head {
            rev: head.rev.to_string(),
        }
    }
}

/// One attempted build of one host's generation, failures included.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Build {
    /// The host this generation is for.
    pub endpoint: EndpointId,
    /// The revision that occasioned it.
    pub rev: Rev,
    /// `Lock::digest(host)`: the build's identity.
    pub digest: Hash,
    /// What the attempt came to.
    pub outcome: build::Outcome,
}

impl TryFrom<wire::Build> for Build {
    type Error = Error;

    fn try_from(build: wire::Build) -> Result<Self> {
        Ok(Build {
            endpoint: endpoint_id("endpoint", &build.endpoint)?,
            rev: build.rev.parse()?,
            digest: Hash::try_from(build.digest.as_slice())?,
            outcome: build.outcome.try_into()?,
        })
    }
}

impl From<&Build> for wire::Build {
    fn from(build: &Build) -> Self {
        wire::Build {
            endpoint: build.endpoint.as_bytes().to_vec(),
            rev: build.rev.to_string(),
            digest: build.digest.as_bytes().to_vec(),
            outcome: build.outcome.into(),
        }
    }
}

/// A host's whole desired state at one revision. Latest wins per host.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Deploy {
    /// The host this desired state is for.
    pub endpoint: EndpointId,
    /// The revision it was derived from.
    pub rev: Rev,
    /// `Lock::digest(host)`: the build's identity.
    pub digest: Hash,
    /// The generation this host runs: the closure's `/nix/store` toplevel.
    pub store_path: StorePath,
    /// The components this host runs.
    pub apps: Vec<App>,
    /// Where the cluster's services are, when this Deploy names them.
    pub topology: Option<Topology>,
    /// The closure's hash sequence: the one address that names every blob the
    /// generation is made of.
    pub closure: Hash,
}

impl TryFrom<wire::Deploy> for Deploy {
    type Error = Error;

    fn try_from(deploy: wire::Deploy) -> Result<Self> {
        Ok(Deploy {
            endpoint: endpoint_id("endpoint", &deploy.endpoint)?,
            rev: deploy.rev.parse()?,
            digest: Hash::try_from(deploy.digest.as_slice())?,
            store_path: deploy.store_path.parse()?,
            apps: deploy.apps.into_iter().map(App::from).collect(),
            topology: deploy.topology.map(Topology::try_from).transpose()?,
            closure: Hash::try_from(deploy.closure.as_slice())?,
        })
    }
}

impl From<&Deploy> for wire::Deploy {
    fn from(deploy: &Deploy) -> Self {
        wire::Deploy {
            endpoint: deploy.endpoint.as_bytes().to_vec(),
            rev: deploy.rev.to_string(),
            digest: deploy.digest.as_bytes().to_vec(),
            store_path: deploy.store_path.to_string(),
            apps: deploy.apps.iter().map(wire::App::from).collect(),
            topology: deploy.topology.as_ref().map(wire::Topology::from),
            closure: deploy.closure.as_bytes().to_vec(),
        }
    }
}

/// One component a host runs, and where it sits.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct App {
    /// The name the host runs it under.
    pub name: String,
    /// Where its bytes sit.
    pub path: String,
}

impl From<wire::App> for App {
    fn from(app: wire::App) -> Self {
        App {
            name: app.name,
            path: app.path,
        }
    }
}

impl From<&App> for wire::App {
    fn from(app: &App) -> Self {
        wire::App {
            name: app.name.clone(),
            path: app.path.clone(),
        }
    }
}

/// What a host reports it is actually running: the observed half of the
/// desired/observed pair.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Status {
    /// The host this reports for.
    pub endpoint: EndpointId,
    /// The Deploy it reports on.
    pub digest: Hash,
    /// What the host came to.
    pub outcome: status::Outcome,
    /// The diagnostic behind the outcome.
    pub detail: String,
}

impl TryFrom<wire::Status> for Status {
    type Error = Error;

    fn try_from(status: wire::Status) -> Result<Self> {
        Ok(Status {
            endpoint: endpoint_id("endpoint", &status.endpoint)?,
            digest: Hash::try_from(status.digest.as_slice())?,
            outcome: status.outcome.try_into()?,
            detail: status.detail,
        })
    }
}

impl From<&Status> for wire::Status {
    fn from(status: &Status) -> Self {
        wire::Status {
            endpoint: status.endpoint.as_bytes().to_vec(),
            digest: status.digest.as_bytes().to_vec(),
            outcome: status.outcome.into(),
            detail: status.detail.clone(),
        }
    }
}

/// This cluster's lock refused at a revision. The log is the cluster's own, so
/// a Refusal names no cluster.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Refusal {
    /// The revision that does not resolve.
    pub rev: Rev,
    /// The refusal, rendered.
    pub detail: String,
}

impl TryFrom<wire::Refusal> for Refusal {
    type Error = Error;

    fn try_from(refusal: wire::Refusal) -> Result<Self> {
        Ok(Refusal {
            rev: refusal.rev.parse()?,
            detail: refusal.detail,
        })
    }
}

impl From<&Refusal> for wire::Refusal {
    fn from(refusal: &Refusal) -> Self {
        wire::Refusal {
            rev: refusal.rev.to_string(),
            detail: refusal.detail.clone(),
        }
    }
}

/// Where the cluster's services are, and who the cluster is: the values every
/// host's config is rendered with, plus the endpoint of every host the lock
/// holds.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Topology {
    /// The log hosts.
    pub log: Vec<EndpointId>,
    /// The object replicas.
    pub object: Vec<EndpointId>,
    /// Every host the lock names: the cluster's membership at this revision.
    pub member: Vec<EndpointId>,
}

impl TryFrom<wire::Topology> for Topology {
    type Error = Error;

    fn try_from(topology: wire::Topology) -> Result<Self> {
        Ok(Topology {
            log: endpoints("log", &topology.log)?,
            object: endpoints("object", &topology.object)?,
            member: endpoints("member", &topology.member)?,
        })
    }
}

impl From<&Topology> for wire::Topology {
    fn from(topology: &Topology) -> Self {
        let bytes = |ids: &[EndpointId]| ids.iter().map(|id| id.as_bytes().to_vec()).collect();
        wire::Topology {
            log: bytes(&topology.log),
            object: bytes(&topology.object),
            member: bytes(&topology.member),
        }
    }
}

/// One store path of a built closure: its narinfo fields plus the blob its NAR
/// bytes live in.
///
/// Idempotent by store hash: the hash determines the path's content, so
/// re-publication repeats the same record. A `PathInfo` names no location;
/// replicas come from topology.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PathInfo {
    /// The path this describes.
    pub store_path: StorePath,
    /// SRI hash of the NAR (`sha256-…`).
    pub nar_hash: String,
    /// The bytes of the NAR.
    pub nar_size: u64,
    /// Every store path this one refers to.
    pub references: Vec<StorePath>,
    /// The signatures a substituter supplied, carried through unverified.
    pub signatures: Vec<String>,
    /// Content-address assertion, when the path is content-addressed.
    pub ca: Option<String>,
    /// The blob holding the NAR bytes.
    pub blob: Hash,
}

impl PathInfo {
    /// Returns the store hash this path is filed under.
    ///
    /// Its own path's digest, so the key of a record and the identity of what
    /// the record describes cannot disagree.
    #[must_use]
    pub fn store_hash(&self) -> &Digest {
        self.store_path.digest()
    }
}

/// One store path, its graph edges and its bytes.
impl Payload for PathInfo {
    const TOPIC: Topic = Topic::PathInfo;
    type Wire = wire::PathInfo;

    fn parse(wire: wire::PathInfo) -> Result<Self> {
        let store_path: StorePath = wire.store_path.parse()?;
        let store_hash: Digest = wire.store_hash.parse()?;
        if store_hash != *store_path.digest() {
            return Err(Error::value(
                "a store hash that is its own store path's digest",
                format!("{store_hash} on {store_path}"),
            ));
        }
        Ok(PathInfo {
            store_path,
            nar_hash: wire.nar_hash,
            nar_size: wire.nar_size,
            references: wire
                .references
                .iter()
                .map(|reference| StorePath::from_base_name(reference))
                .collect::<Result<_>>()?,
            signatures: wire.signatures,
            ca: wire.ca,
            blob: Hash::try_from(wire.blob.as_slice())?,
        })
    }
}

impl From<&PathInfo> for wire::PathInfo {
    fn from(info: &PathInfo) -> Self {
        wire::PathInfo {
            store_path: info.store_path.to_string(),
            store_hash: info.store_hash().to_string(),
            nar_hash: info.nar_hash.clone(),
            nar_size: info.nar_size,
            references: info.references.iter().map(StorePath::base_name).collect(),
            signatures: info.signatures.clone(),
            ca: info.ca.clone(),
            blob: info.blob.as_bytes().to_vec(),
        }
    }
}

/// One build's words, and the record that says there are no more.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Output {
    /// The build these words belong to.
    pub digest: Hash,
    /// What this record carries.
    pub kind: output::Kind,
}

/// One build's words, and the record that ends them.
impl Payload for Output {
    const TOPIC: Topic = Topic::Output;
    type Wire = wire::Output;

    fn parse(wire: wire::Output) -> Result<Self> {
        Ok(Output {
            digest: Hash::try_from(wire.digest.as_slice())?,
            kind: match wire.kind {
                Some(wire::output::Kind::Line(line)) => output::Kind::Line(line.try_into()?),
                Some(wire::output::Kind::End(wire::End {})) => output::Kind::End,
                None => {
                    return Err(Error::value(
                        "an output record this belmont reads",
                        "one it predates",
                    ));
                }
            },
        })
    }
}

impl From<&Output> for wire::Output {
    fn from(output: &Output) -> Self {
        wire::Output {
            digest: output.digest.as_bytes().to_vec(),
            kind: Some(match &output.kind {
                output::Kind::Line(line) => wire::output::Kind::Line(line.into()),
                output::Kind::End => wire::output::Kind::End(wire::End {}),
            }),
        }
    }
}

/// One line of a build's words.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Line {
    /// The stream it came from.
    pub stream: Stream,
    /// The words themselves.
    pub text: String,
}

impl TryFrom<wire::Line> for Line {
    type Error = Error;

    fn try_from(line: wire::Line) -> Result<Self> {
        Ok(Line {
            stream: line.stream.try_into()?,
            text: line.text,
        })
    }
}

impl From<&Line> for wire::Line {
    fn from(line: &Line) -> Self {
        wire::Line {
            stream: line.stream.into(),
            text: line.text.clone(),
        }
    }
}

/// Returns the content type an `M` is carried under.
///
/// # Examples
///
/// ```
/// use protocol::{Event, content_type, message_name};
///
/// let carried = content_type::<Event>();
/// assert_eq!(carried, "application/x-protobuf; type=belmont.v1.Event");
/// assert_eq!(message_name(&carried), Some("belmont.v1.Event"));
/// ```
#[must_use]
pub fn content_type<M: Payload>() -> String {
    content_type_for(&<M::Wire as prost::Name>::full_name())
}

/// Returns the content type naming the protobuf message `full_name`.
///
/// [`content_type`] is the typed front.
pub(crate) fn content_type_for(full_name: &str) -> String {
    format!("application/x-protobuf; type={full_name}")
}

/// Returns the message a content type names, or `None` when it names none.
///
/// The media type's parameters are parsed, and the one named exactly `type`
/// carries the name. Every other parameter is tolerated wherever it sits, so a
/// producer that adds its own still names its message, and a parameter whose
/// name merely ends in `type`, or one whose value spells `type=`, names
/// nothing.
#[must_use]
pub fn message_name(content_type: &str) -> Option<&str> {
    content_type
        .split(';')
        .skip(1)
        .filter_map(|parameter| parameter.split_once('='))
        .find(|(name, _)| name.trim() == "type")
        .map(|(_, name)| name.trim())
}

impl From<Head> for Event {
    fn from(head: Head) -> Self {
        Event::Head(head)
    }
}

impl From<Build> for Event {
    fn from(build: Build) -> Self {
        Event::Build(build)
    }
}

impl From<Deploy> for Event {
    fn from(deploy: Deploy) -> Self {
        Event::Deploy(deploy)
    }
}

impl From<Status> for Event {
    fn from(status: Status) -> Self {
        Event::Status(status)
    }
}

impl From<Refusal> for Event {
    fn from(refusal: Refusal) -> Self {
        Event::Refusal(refusal)
    }
}

/// Returns every endpoint id in one repeated field, parsed.
fn endpoints(field: &'static str, raw: &[Vec<u8>]) -> Result<Vec<EndpointId>> {
    raw.iter().map(|bytes| endpoint_id(field, bytes)).collect()
}

/// Returns an endpoint id off the wire: 32 bytes that are an ed25519 public
/// key.
///
/// The one reading of every `endpoint` field the log carries.
pub(crate) fn endpoint_id(field: &'static str, bytes: &[u8]) -> Result<EndpointId> {
    EndpointId::try_from(bytes).map_err(|source| Error::Endpoint { field, source })
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeSet;

    use prost::Message;

    use super::*;

    fn endpoint(n: u8) -> EndpointId {
        iroh_base::SecretKey::from_bytes(&[n; 32]).public()
    }

    fn rev() -> Rev {
        "e4bae1bd10c9c57b2cf517953ab70060a828ee6f".parse().unwrap()
    }

    fn store_path(name: &str) -> StorePath {
        format!("/nix/store/7dcp118s2w5k5h55n3a8w8vyxyj1yyli-{name}")
            .parse()
            .unwrap()
    }

    // Renders `payload` as the bytes the log carries, and reads them back.
    fn round_trip<M: Payload + PartialEq + fmt::Debug>(payload: &M) {
        let encoded = M::Wire::from(payload).encode_to_vec();
        let wire = M::Wire::decode(encoded.as_slice()).expect("the message it was written as");
        assert_eq!(&M::parse(wire).expect("the message it renders"), payload);
    }

    fn path_info() -> PathInfo {
        PathInfo {
            store_path: store_path("hello-1.0"),
            nar_hash: "sha256-x".into(),
            nar_size: 300,
            references: vec![store_path("glibc-2.39")],
            signatures: vec!["cluster:s".into()],
            ca: Some("fixed:r".into()),
            blob: Hash::from([0x0b; 32]),
        }
    }

    fn deploy() -> Deploy {
        Deploy {
            endpoint: endpoint(1),
            rev: rev(),
            digest: Hash::from([0xaa; 32]),
            store_path: store_path("toplevel"),
            apps: vec![App {
                name: "hello".into(),
                path: "/nix/store/0-hello".into(),
            }],
            topology: Some(Topology {
                log: vec![endpoint(1)],
                object: vec![endpoint(2), endpoint(3)],
                member: vec![endpoint(1), endpoint(2), endpoint(3)],
            }),
            closure: Hash::from([0xcc; 32]),
        }
    }

    // Every message the log carries renders as its wire form and reads back as
    // itself: a field belmont cannot render back is a field it cannot hold.
    #[test]
    fn every_payload_renders_as_the_wire_and_reads_back_as_itself() {
        for event in [
            Event::Head(Head { rev: rev() }),
            Event::Build(Build {
                endpoint: endpoint(1),
                rev: rev(),
                digest: Hash::from([0xaa; 32]),
                outcome: build::Outcome::Built,
            }),
            Event::Deploy(deploy()),
            Event::Status(Status {
                endpoint: endpoint(1),
                digest: Hash::from([0xcd; 32]),
                outcome: status::Outcome::Switched,
                detail: "switched".into(),
            }),
            Event::Refusal(Refusal {
                rev: rev(),
                detail: "unresolved".into(),
            }),
        ] {
            round_trip(&event);
        }
        round_trip(&path_info());
        round_trip(&Output {
            digest: Hash::from([0xcd; 32]),
            kind: output::Kind::Line(Line {
                stream: Stream::Stderr,
                text: "error: no".into(),
            }),
        });
        round_trip(&Output {
            digest: Hash::from([0xcd; 32]),
            kind: output::Kind::End,
        });
    }

    // The store hash is the store path's own digest, so it is never a second
    // value that could disagree with the path, carry a slash, or file a record
    // under a key no lookup reaches.
    #[test]
    fn a_store_hash_that_is_not_its_own_paths_digest_is_refused() {
        let info = wire::PathInfo::from(&path_info());
        assert_eq!(info.store_hash, "7dcp118s2w5k5h55n3a8w8vyxyj1yyli");

        for wrong in [
            "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
            "/etc/passwd/aaaaaaaaaaaaaaaaaaaa",
            "short",
        ] {
            let crafted = wire::PathInfo {
                store_hash: wrong.into(),
                ..info.clone()
            };
            assert!(PathInfo::parse(crafted).is_err(), "{wrong}");
        }
    }

    // A store path is nix's grammar or it is no store path, so nothing above
    // this crate ever holds one that names a binary outside the store.
    #[test]
    fn a_deploy_naming_no_store_path_is_refused() {
        let deploy = wire::Deploy::from(&deploy());
        for wrong in [
            "/etc/passwd",
            "/nix/store/7dcp118s2w5k5h55n3a8w8vyxyj1yyli-x/bin/sh",
            "",
        ] {
            let crafted = wire::Deploy {
                store_path: wrong.into(),
                ..deploy.clone()
            };
            assert!(Deploy::try_from(crafted).is_err(), "{wrong}");
        }
    }

    // An endpoint of any other length names no host: the same refusal in every
    // fold, rather than a record that silently matches nobody in one of them.
    #[test]
    fn an_endpoint_that_is_no_public_key_is_refused_with_its_field_named() {
        let topology = wire::Topology {
            log: vec![vec![7; 31]],
            object: vec![],
            member: vec![],
        };
        let err = crate::Report::from(&Topology::try_from(topology).unwrap_err()).to_string();
        assert!(err.contains("`log`"), "{err}");
        assert!(err.contains("not a valid public key"), "{err}");

        let topology = wire::Topology {
            log: vec![],
            object: vec![],
            member: vec![vec![7; 31]],
        };
        let err = crate::Report::from(&Topology::try_from(topology).unwrap_err()).to_string();
        assert!(err.contains("`member`"), "{err}");

        let deploy = wire::Deploy {
            endpoint: vec![7; 31],
            ..wire::Deploy::from(&deploy())
        };
        assert!(Deploy::try_from(deploy).is_err());
    }

    // A digest of any other length names no build, so it never keys a map a
    // lookup by 32 bytes could not reach.
    #[test]
    fn a_digest_of_another_length_is_refused() {
        for wrong in [0, 31, 33, 64] {
            let deploy = wire::Deploy {
                digest: vec![0xaa; wrong],
                ..wire::Deploy::from(&deploy())
            };
            assert!(Deploy::try_from(deploy).is_err(), "{wrong}");

            let info = wire::PathInfo {
                blob: vec![0xab; wrong],
                ..wire::PathInfo::from(&path_info())
            };
            assert!(PathInfo::parse(info).is_err(), "{wrong}");
        }
    }

    // The five message types each take one number, and an event this reader
    // predates carries no kind at all: it is refused where every other
    // unreadable record is, and never reaches a fold as a fact.
    #[test]
    fn event_pins_its_field_numbers() {
        let head = wire::Event {
            kind: Some(wire::event::Kind::Head(wire::Head {
                rev: "abc123".into(),
            })),
        };
        assert_eq!(
            head.encode_to_vec(),
            [0x0a, 8, 0x0a, 6, b'a', b'b', b'c', b'1', b'2', b'3']
        );

        let build = wire::Event {
            kind: Some(wire::event::Kind::Build(wire::Build {
                endpoint: vec![],
                rev: String::new(),
                digest: vec![0xaa],
                outcome: build::Outcome::Built.into(),
            })),
        };
        assert_eq!(build.encode_to_vec(), [0x12, 5, 0x1a, 1, 0xaa, 0x20, 1]);

        let refusal = wire::Event {
            kind: Some(wire::event::Kind::Refusal(wire::Refusal {
                rev: "abc123".into(),
                detail: String::new(),
            })),
        };
        assert_eq!(
            refusal.encode_to_vec(),
            [0x2a, 8, 0x0a, 6, b'a', b'b', b'c', b'1', b'2', b'3']
        );

        let unknown = wire::Event::decode([0x7a, 0].as_slice()).unwrap();
        assert_eq!(unknown.kind, None);
        assert!(Event::parse(unknown).is_err());
    }

    // The cluster's lock refused at a revision. A Refusal names no cluster
    // because the log is the cluster's own.
    #[test]
    fn refusal_pins_its_field_numbers() {
        let refusal = wire::Refusal {
            rev: "abc123".into(),
            detail: "unresolved".into(),
        };
        let mut expected = Vec::new();
        expected.extend_from_slice(&[0x0a, 6]); // 1: rev
        expected.extend_from_slice(b"abc123");
        expected.extend_from_slice(&[0x12, 10]); // 2: detail
        expected.extend_from_slice(b"unresolved");
        assert_eq!(refusal.encode_to_vec(), expected);
    }

    // The endpoint and the digest are raw bytes, so a renumbering cannot move
    // one into the other.
    #[test]
    fn status_pins_its_field_numbers() {
        let status = wire::Status {
            endpoint: endpoint(1).as_bytes().to_vec(),
            digest: vec![0xcd; 2],
            outcome: status::Outcome::Switched.into(),
            detail: "switched".into(),
        };
        let mut expected = Vec::new();
        expected.extend_from_slice(&[0x0a, 32]); // 1: endpoint
        expected.extend_from_slice(endpoint(1).as_bytes());
        expected.extend_from_slice(&[0x12, 2]); // 2: digest
        expected.extend_from_slice(&[0xcd, 0xcd]);
        expected.extend_from_slice(&[0x18, 1]); // 3: outcome
        expected.extend_from_slice(&[0x22, 8]); // 4: detail
        expected.extend_from_slice(b"switched");
        assert_eq!(status.encode_to_vec(), expected);
    }

    // 3 carried the retired `relay` and stays retired, so no byte of a Topology
    // ever lands on it.
    #[test]
    fn topology_encodes_past_the_retired_relay() {
        let topology = wire::Topology {
            log: vec![vec![0xab; 32]],
            object: vec![vec![0xcd; 32], vec![0xef; 32]],
            member: vec![vec![0x01; 32]],
        };
        let mut expected = Vec::new();
        expected.extend_from_slice(&[0x0a, 32]); // 1: log
        expected.extend_from_slice(&[0xab; 32]);
        expected.extend_from_slice(&[0x12, 32]); // 2: object, since 3 is retired
        expected.extend_from_slice(&[0xcd; 32]);
        expected.extend_from_slice(&[0x12, 32]);
        expected.extend_from_slice(&[0xef; 32]);
        expected.extend_from_slice(&[0x22, 32]); // 4: member, past the retired 3
        expected.extend_from_slice(&[0x01; 32]);
        assert_eq!(topology.encode_to_vec(), expected);
    }

    // The whole desired state, so a renumbering cannot move a secret into an
    // app or a digest into a revision.
    #[test]
    fn deploy_pins_its_field_numbers() {
        let deploy = wire::Deploy {
            endpoint: vec![0xab; 32],
            rev: "abc123".into(),
            digest: vec![0xcd; 2],
            store_path: "/nix/store/0-toplevel".into(),
            apps: vec![],
            topology: Some(wire::Topology {
                log: vec![vec![0xab; 32]],
                object: vec![],
                member: vec![],
            }),
            closure: vec![0xef; 32],
        };
        let mut expected = Vec::new();
        expected.extend_from_slice(&[0x0a, 32]); // 1: endpoint
        expected.extend_from_slice(&[0xab; 32]);
        expected.extend_from_slice(&[0x12, 6]); // 2: rev
        expected.extend_from_slice(b"abc123");
        expected.extend_from_slice(&[0x1a, 2]); // 3: digest
        expected.extend_from_slice(&[0xcd, 0xcd]);
        expected.extend_from_slice(&[0x22, 21]); // 4: store_path
        expected.extend_from_slice(b"/nix/store/0-toplevel");
        expected.extend_from_slice(&[0x3a, 34]); // 7: topology
        expected.extend_from_slice(&[0x0a, 32]);
        expected.extend_from_slice(&[0xab; 32]);
        expected.extend_from_slice(&[0x42, 32]); // 8: closure
        expected.extend_from_slice(&[0xef; 32]);
        assert_eq!(deploy.encode_to_vec(), expected);
    }

    // The digest keys every record, and the terminal record is a kind of its
    // own rather than a line.
    #[test]
    fn output_pins_its_field_numbers() {
        let line = wire::Output {
            digest: vec![0xcd; 2],
            kind: Some(wire::output::Kind::Line(wire::Line {
                stream: Stream::Stderr.into(),
                text: "error: no".into(),
            })),
        };
        let mut expected = Vec::new();
        expected.extend_from_slice(&[0x0a, 2]); // 1: digest
        expected.extend_from_slice(&[0xcd, 0xcd]);
        expected.extend_from_slice(&[0x12, 13]); // 2: line
        expected.extend_from_slice(&[0x08, 2]); // 1: stream
        expected.extend_from_slice(&[0x12, 9]); // 2: text
        expected.extend_from_slice(b"error: no");
        assert_eq!(line.encode_to_vec(), expected);

        let end = wire::Output {
            digest: vec![0xcd; 2],
            kind: Some(wire::output::Kind::End(wire::End {})),
        };
        assert_eq!(end.encode_to_vec(), [0x0a, 2, 0xcd, 0xcd, 0x1a, 0]);
    }

    // Every field of the message a host's narinfo is rendered from, so a
    // renumbering cannot silently move a signature into a reference or a size
    // into a name.
    #[test]
    fn path_info_pins_its_field_numbers() {
        let info = wire::PathInfo {
            store_path: "/nix/store/aa-hi".into(),
            store_hash: "aa".into(),
            nar_hash: "sha256-x".into(),
            nar_size: 300,
            references: vec!["bb-lib".into()],
            signatures: vec!["cluster:s".into()],
            ca: Some("fixed:r".into()),
            blob: vec![0x0b; 32],
        };
        let mut expected = Vec::new();
        expected.extend_from_slice(&[0x0a, 16]); // 1: store_path
        expected.extend_from_slice(b"/nix/store/aa-hi");
        expected.extend_from_slice(&[0x12, 2]); // 2: store_hash
        expected.extend_from_slice(b"aa");
        expected.extend_from_slice(&[0x1a, 8]); // 3: nar_hash
        expected.extend_from_slice(b"sha256-x");
        expected.extend_from_slice(&[0x20, 0xac, 0x02]); // 4: nar_size, varint 300
        expected.extend_from_slice(&[0x2a, 6]); // 5: references
        expected.extend_from_slice(b"bb-lib");
        expected.extend_from_slice(&[0x32, 9]); // 6: signatures
        expected.extend_from_slice(b"cluster:s");
        expected.extend_from_slice(&[0x3a, 7]); // 7: ca
        expected.extend_from_slice(b"fixed:r");
        expected.extend_from_slice(&[0x4a, 32]); // 9: blob, since 8 is retired
        expected.extend_from_slice(&[0x0b; 32]);
        assert_eq!(info.encode_to_vec(), expected);
    }

    // A domain message lands on the numbers the wire pins: the rendering a
    // publish takes and the one pinned above are the same rendering.
    #[test]
    fn a_domain_deploy_renders_onto_the_pinned_numbers() {
        let deploy = Deploy {
            endpoint: endpoint(1),
            rev: rev(),
            digest: Hash::from([0xaa; 32]),
            store_path: store_path("toplevel"),
            apps: Vec::new(),
            topology: None,
            closure: Hash::from([0xcc; 32]),
        };
        let mut expected = Vec::new();
        expected.extend_from_slice(&[0x0a, 32]); // 1: endpoint
        expected.extend_from_slice(endpoint(1).as_bytes());
        expected.extend_from_slice(&[0x12, 40]); // 2: rev
        expected.extend_from_slice(b"e4bae1bd10c9c57b2cf517953ab70060a828ee6f");
        expected.extend_from_slice(&[0x1a, 32]); // 3: digest
        expected.extend_from_slice(&[0xaa; 32]);
        expected.extend_from_slice(&[0x22, 52]); // 4: store_path
        expected.extend_from_slice(b"/nix/store/7dcp118s2w5k5h55n3a8w8vyxyj1yyli-toplevel");
        expected.extend_from_slice(&[0x42, 32]); // 8: closure
        expected.extend_from_slice(&[0xcc; 32]);
        assert_eq!(wire::Deploy::from(&deploy).encode_to_vec(), expected);
    }

    // The growth the open enum buys, and the boundary that makes it safe. A
    // record a later belmont published decodes whole, and reading its outcome
    // is a refusal: it is never mistaken for a state this reader knows. The
    // mandatory zero and the retired `OUTCOME_REFUSED` are refused by the same
    // boundary, so no wire value reaches a reader as an outcome it did not
    // publish.
    #[test]
    fn outcome_this_reader_predates_is_refused_and_never_read_as_a_known_one() {
        let status = wire::Status {
            outcome: 7,
            ..wire::Status::from(&Status {
                endpoint: endpoint(1),
                digest: Hash::from([0; 32]),
                outcome: status::Outcome::Failed,
                detail: String::new(),
            })
        };
        let decoded = wire::Status::decode(status.encode_to_vec().as_slice()).unwrap();
        assert_eq!(decoded.outcome, 7);
        let err = Status::try_from(decoded).unwrap_err().to_string();
        assert!(err.contains('7'), "{err}");

        assert!(status::Outcome::try_from(0).is_err());
        assert!(build::Outcome::try_from(0).is_err());
        assert!(Stream::try_from(0).is_err());
        assert!(build::Outcome::try_from(3).is_err());
    }

    // Every outcome the workspace publishes rides the wire as its own number
    // and reads back as itself.
    #[test]
    fn domain_outcome_rides_the_wire_as_itself() {
        for outcome in [build::Outcome::Built, build::Outcome::Failed] {
            assert_eq!(
                build::Outcome::try_from(i32::from(outcome)).unwrap(),
                outcome
            );
        }
        for outcome in [status::Outcome::Switched, status::Outcome::Failed] {
            assert_eq!(
                status::Outcome::try_from(i32::from(outcome)).unwrap(),
                outcome
            );
        }
        for stream in [Stream::Stdout, Stream::Stderr] {
            assert_eq!(Stream::try_from(i32::from(stream)).unwrap(), stream);
        }
    }

    // Sealing closes the implementor set but says nothing about the map from
    // payload to topic; two payloads on one topic would compile and every
    // reader would then warn and skip in silence. The set being closed is what
    // makes one exhaustive check settle it: the match below has no wildcard,
    // so a fourth topic does not compile until it is named here with the
    // payload that binds it.
    #[test]
    fn each_payload_binds_a_topic_no_other_binds() {
        let payload_of = |topic: Topic| match topic {
            Topic::Event => Event::TOPIC,
            Topic::PathInfo => PathInfo::TOPIC,
            Topic::Output => Output::TOPIC,
        };
        let bound = [Event::TOPIC, PathInfo::TOPIC, Output::TOPIC];
        for topic in bound {
            assert_eq!(payload_of(topic), topic);
        }
        assert_eq!(BTreeSet::from(bound).len(), bound.len());
    }

    // The names the broker addresses the topics by, and the content type both
    // sides of the log agree on: the package's full message name.
    #[test]
    fn topic_carries_one_message_type() {
        assert_eq!(Event::TOPIC.as_str(), "event");
        assert_eq!(PathInfo::TOPIC.as_str(), "path-info");
        assert_eq!(Output::TOPIC.as_str(), "output");

        let ct = content_type::<Event>();
        assert_eq!(ct, "application/x-protobuf; type=belmont.v1.Event");
        assert_eq!(message_name(&ct), Some("belmont.v1.Event"));
        assert_eq!(
            content_type::<PathInfo>(),
            "application/x-protobuf; type=belmont.v1.PathInfo"
        );
        assert_eq!(
            content_type::<Output>(),
            "application/x-protobuf; type=belmont.v1.Output"
        );
        assert_eq!(
            message_name("application/x-protobuf; type=belmont.v1.Event; charset=utf-8"),
            Some("belmont.v1.Event")
        );
        assert_eq!(message_name("application/json"), None);
    }

    // The type is one media-type parameter among others, so a name that merely
    // ends in `type` and a `type=` inside another parameter's quoted value both
    // read as what they are. A content type is the one check between a topic
    // and its message, and a crafted one must not walk a foreign message past
    // it.
    #[test]
    fn crafted_content_type_names_the_message_its_type_parameter_names() {
        // A parameter whose name merely ends in `type`.
        assert_eq!(
            message_name(
                "application/x-protobuf; subtype=belmont.v1.Head; type=belmont.v1.PathInfo"
            ),
            Some("belmont.v1.PathInfo")
        );
        // A `type=` inside an earlier parameter's quoted value.
        assert_eq!(
            message_name(
                "application/x-protobuf; note=\"type=belmont.v1.Head; x\"; type=belmont.v1.PathInfo"
            ),
            Some("belmont.v1.PathInfo")
        );
        // A content type carrying no `type` parameter at all names no message,
        // however much of the word it spells.
        assert_eq!(
            message_name("application/x-protobuf; contenttype=belmont.v1.Head"),
            None
        );
        // Other parameters are tolerated on either side of the type.
        assert_eq!(
            message_name("application/x-protobuf; charset=utf-8; type=belmont.v1.Event"),
            Some("belmont.v1.Event")
        );
    }
}
