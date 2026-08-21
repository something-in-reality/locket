//! The log's three messages: every record is carried on the log as protobuf
//! bytes under a content type naming the message, on the one topic its type
//! binds.

use iroh_base::EndpointId;

use crate::error::{Error, Result};
use crate::wire;
pub use crate::wire::{
    App, Build, Deploy, End, Event, Head, Line, Output, PathInfo, Refusal, Secret, Status,
    Topology, event, output,
};

/// `Build`'s domain: what one attempt of one generation came to.
pub mod build {
    use crate::error::{Error, Result};
    use crate::wire;

    /// What a build attempt came to.
    ///
    /// The wire carries proto3's mandatory zero and whatever a later belmont
    /// adds; this is what the workspace reads, and a record carrying anything
    /// else is a refusal.
    ///
    /// `Build.outcome` is declared `int32`, so the generated message offers no
    /// reading of its own and this is the only one:
    ///
    /// ```compile_fail,E0599
    /// let _ = protocol::Build::default().outcome();
    /// ```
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
        /// [`Error::Wire`] when the record carries any other outcome.
        fn try_from(value: i32) -> Result<Self> {
            match wire::build::Outcome::try_from(value) {
                Ok(wire::build::Outcome::Built) => Ok(Outcome::Built),
                Ok(wire::build::Outcome::Failed) => Ok(Outcome::Failed),
                Ok(wire::build::Outcome::Unspecified) | Err(_) => Err(Error::Wire {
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
    /// else is a refusal.
    ///
    /// `Status.outcome` is declared `int32`, so the generated message offers no
    /// reading of its own and this is the only one:
    ///
    /// ```compile_fail,E0599
    /// let _ = protocol::Status::default().outcome();
    /// ```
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
        /// [`Error::Wire`] when the record carries any other outcome.
        fn try_from(value: i32) -> Result<Self> {
            match wire::status::Outcome::try_from(value) {
                Ok(wire::status::Outcome::Switched) => Ok(Outcome::Switched),
                Ok(wire::status::Outcome::Failed) => Ok(Outcome::Failed),
                Ok(wire::status::Outcome::Unspecified) | Err(_) => Err(Error::Wire {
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

/// The stream one line of a build's words came from.
///
/// The wire carries proto3's mandatory zero and whatever a later belmont adds;
/// this is what the workspace reads, and a record carrying anything else is a
/// refusal.
///
/// `Line.stream` is declared `int32`, so the generated message offers no
/// reading of its own and this is the only one:
///
/// ```compile_fail,E0599
/// let _ = protocol::Line::default().stream();
/// ```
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
    /// [`Error::Wire`] when the record carries any other stream.
    fn try_from(value: i32) -> Result<Self> {
        match wire::Stream::try_from(value) {
            Ok(wire::Stream::Stdout) => Ok(Stream::Stdout),
            Ok(wire::Stream::Stderr) => Ok(Stream::Stderr),
            Ok(wire::Stream::Unspecified) | Err(_) => Err(Error::Wire {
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

/// A message the log carries, and the topic that carries it.
///
/// One topic carries one message type: a topic is a subscription, so
/// everything in it is downloaded by everyone who reads it. Message types that
/// need one order share a topic by sharing a sum, and [`Event`] is that sum.
///
/// Sealed: the set of payloads is closed to extension from outside, so a
/// topic has exactly one message type in the whole workspace.
pub trait Payload: sealed::Sealed + prost::Message + prost::Name + Default {
    /// The topic that carries this message type.
    const TOPIC: &'static str;
}

mod sealed {
    pub trait Sealed {}
    impl Sealed for super::Event {}
    impl Sealed for super::PathInfo {}
    impl Sealed for super::Output {}
}

/// The cluster's own Head, Build, Deploy, Status and Refusal in one order.
impl Payload for Event {
    const TOPIC: &'static str = "event";
}

/// One store path, its graph edges and its bytes.
impl Payload for PathInfo {
    const TOPIC: &'static str = "path-info";
}

/// One build's words, and the record that ends them.
impl Payload for Output {
    const TOPIC: &'static str = "output";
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
pub fn content_type<M: prost::Name>() -> String {
    content_type_for(&M::full_name())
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
        Event {
            kind: Some(event::Kind::Head(head)),
        }
    }
}

impl From<Build> for Event {
    fn from(build: Build) -> Self {
        Event {
            kind: Some(event::Kind::Build(build)),
        }
    }
}

impl From<Deploy> for Event {
    fn from(deploy: Deploy) -> Self {
        Event {
            kind: Some(event::Kind::Deploy(deploy)),
        }
    }
}

impl From<Status> for Event {
    fn from(status: Status) -> Self {
        Event {
            kind: Some(event::Kind::Status(status)),
        }
    }
}

impl From<Refusal> for Event {
    fn from(refusal: Refusal) -> Self {
        Event {
            kind: Some(event::Kind::Refusal(refusal)),
        }
    }
}

impl Build {
    /// Returns the host this generation is for.
    ///
    /// # Errors
    ///
    /// [`Error::Endpoint`] when the field is no public key.
    pub fn endpoint(&self) -> Result<EndpointId> {
        endpoint_id("endpoint", &self.endpoint)
    }
}

impl Deploy {
    /// Returns the host this desired state is for.
    ///
    /// # Errors
    ///
    /// [`Error::Endpoint`] when the field is no public key.
    pub fn endpoint(&self) -> Result<EndpointId> {
        endpoint_id("endpoint", &self.endpoint)
    }
}

impl Status {
    /// Returns the Status that `endpoint` acted on the Deploy `digest` names.
    ///
    /// Taking the outcome as a [`status::Outcome`] is how one is never
    /// published as `OUTCOME_UNSPECIFIED`.
    #[must_use]
    pub fn new(
        endpoint: &EndpointId,
        digest: impl Into<Vec<u8>>,
        outcome: status::Outcome,
        detail: impl Into<String>,
    ) -> Self {
        Status {
            endpoint: endpoint.as_bytes().to_vec(),
            digest: digest.into(),
            outcome: outcome.into(),
            detail: detail.into(),
        }
    }

    /// Returns the host this reports for.
    ///
    /// # Errors
    ///
    /// [`Error::Endpoint`] when the field is no public key.
    pub fn endpoint(&self) -> Result<EndpointId> {
        endpoint_id("endpoint", &self.endpoint)
    }
}

impl PathInfo {
    /// Returns the blob holding this path's nar bytes.
    ///
    /// A BLAKE3 address is 32 bytes, so the whole of the reading is one array
    /// conversion, and a `PathInfo` carrying anything else names no blob.
    ///
    /// # Errors
    ///
    /// [`Error::Wire`] when the field is not 32 bytes.
    pub fn blob(&self) -> Result<[u8; 32]> {
        <[u8; 32]>::try_from(self.blob.as_slice()).map_err(|_| Error::Wire {
            expected: "a blob address of 32 bytes",
            found: format!(
                "{} bytes on the path info for `{}`",
                self.blob.len(),
                self.store_hash
            ),
        })
    }
}

impl Topology {
    /// Returns the topology a Deploy carries: where the services are, as the
    /// values every host's config is rendered with.
    #[must_use]
    pub fn new(log: &[EndpointId], object: &[EndpointId]) -> Self {
        let bytes = |ids: &[EndpointId]| ids.iter().map(|id| id.as_bytes().to_vec()).collect();
        Topology {
            log: bytes(log),
            object: bytes(object),
        }
    }

    /// Returns the log hosts' endpoints, parsed.
    ///
    /// # Errors
    ///
    /// [`Error::Endpoint`] when one of them is no public key.
    pub fn log_endpoints(&self) -> Result<Vec<EndpointId>> {
        endpoints("log", &self.log)
    }

    /// Returns the object replicas' endpoints, parsed.
    ///
    /// # Errors
    ///
    /// [`Error::Endpoint`] when one of them is no public key.
    pub fn object_endpoints(&self) -> Result<Vec<EndpointId>> {
        endpoints("object", &self.object)
    }
}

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
    use prost::Message;

    use super::*;

    fn endpoint(n: u8) -> EndpointId {
        iroh_base::SecretKey::from_bytes(&[n; 32]).public()
    }

    #[test]
    fn deploy_survives_the_wire_inside_its_event() {
        let deploy = Deploy {
            endpoint: endpoint(1).as_bytes().to_vec(),
            rev: "abc123".into(),
            digest: vec![0xaa; 32],
            store_path: "/nix/store/0-toplevel".into(),
            apps: vec![App {
                name: "hello".into(),
                path: "/nix/store/0-hello".into(),
            }],
            secrets: vec![Secret {
                path: "/etc/token".into(),
                blob: vec![0xbb; 4],
            }],
            topology: Some(Topology::new(&[endpoint(1)], &[endpoint(2), endpoint(3)])),
        };
        let event = Event::from(deploy.clone());
        let decoded = Event::decode(event.encode_to_vec().as_slice()).unwrap();
        assert_eq!(decoded.kind, Some(event::Kind::Deploy(deploy)));

        let Some(event::Kind::Deploy(deploy)) = decoded.kind else {
            panic!("the deploy");
        };
        assert_eq!(deploy.endpoint().unwrap(), endpoint(1));
        let topology = deploy.topology.unwrap();
        assert_eq!(topology.log_endpoints().unwrap(), vec![endpoint(1)]);
        assert_eq!(
            topology.object_endpoints().unwrap(),
            vec![endpoint(2), endpoint(3)]
        );
    }

    #[test]
    fn malformed_endpoint_is_refused_with_its_field_named() {
        let topology = Topology {
            log: vec![vec![7; 31]],
            object: vec![],
        };
        let err = crate::Report::from(&topology.log_endpoints().unwrap_err()).to_string();
        assert!(err.contains("`log`"), "{err}");
        assert!(err.contains("not a valid public key"), "{err}");
    }

    // The five message types each take one number, and an event this reader
    // predates carries no kind at all.
    #[test]
    fn event_pins_its_field_numbers() {
        let head = Event::from(Head {
            rev: "abc123".into(),
        });
        assert_eq!(
            head.encode_to_vec(),
            [0x0a, 8, 0x0a, 6, b'a', b'b', b'c', b'1', b'2', b'3']
        );

        let build = Event::from(Build {
            endpoint: vec![],
            rev: String::new(),
            digest: vec![0xaa],
            outcome: build::Outcome::Built.into(),
        });
        assert_eq!(build.encode_to_vec(), [0x12, 5, 0x1a, 1, 0xaa, 0x20, 1]);

        let refusal = Event::from(Refusal {
            rev: "abc123".into(),
            detail: String::new(),
        });
        assert_eq!(
            refusal.encode_to_vec(),
            [0x2a, 8, 0x0a, 6, b'a', b'b', b'c', b'1', b'2', b'3']
        );

        let unknown = Event::decode([0x7a, 0].as_slice()).unwrap();
        assert_eq!(unknown.kind, None);
    }

    // The cluster's lock refused at a revision. A Refusal names no cluster
    // because the log is the cluster's own.
    #[test]
    fn refusal_pins_its_field_numbers() {
        let refusal = Refusal {
            rev: "abc123".into(),
            detail: "unresolved".into(),
        };
        let mut expected = Vec::new();
        expected.extend_from_slice(&[0x0a, 6]); // 1: rev
        expected.extend_from_slice(b"abc123");
        expected.extend_from_slice(&[0x12, 10]); // 2: detail
        expected.extend_from_slice(b"unresolved");
        assert_eq!(refusal.encode_to_vec(), expected);

        let decoded =
            Event::decode(Event::from(refusal.clone()).encode_to_vec().as_slice()).unwrap();
        assert_eq!(decoded.kind, Some(event::Kind::Refusal(refusal)));
    }

    // The endpoint and the digest are raw bytes, so a renumbering cannot move
    // one into the other.
    #[test]
    fn status_pins_its_field_numbers() {
        let status = Status::new(
            &endpoint(1),
            vec![0xcd; 2],
            status::Outcome::Switched,
            "switched",
        );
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
        let topology = Topology {
            log: vec![vec![0xab; 32]],
            object: vec![vec![0xcd; 32], vec![0xef; 32]],
        };
        let mut expected = Vec::new();
        expected.extend_from_slice(&[0x0a, 32]); // 1: log
        expected.extend_from_slice(&[0xab; 32]);
        expected.extend_from_slice(&[0x12, 32]); // 2: object, since 3 is retired
        expected.extend_from_slice(&[0xcd; 32]);
        expected.extend_from_slice(&[0x12, 32]);
        expected.extend_from_slice(&[0xef; 32]);
        assert_eq!(topology.encode_to_vec(), expected);
    }

    // The whole desired state, so a renumbering cannot move a secret into an
    // app or a digest into a revision.
    #[test]
    fn deploy_pins_its_field_numbers() {
        let deploy = Deploy {
            endpoint: vec![0xab; 32],
            rev: "abc123".into(),
            digest: vec![0xcd; 2],
            store_path: "/nix/store/0-toplevel".into(),
            apps: vec![],
            secrets: vec![],
            topology: Some(Topology {
                log: vec![vec![0xab; 32]],
                object: vec![],
            }),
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
        assert_eq!(deploy.encode_to_vec(), expected);
    }

    // The digest keys every record, and the terminal record is a kind of its
    // own rather than a line.
    #[test]
    fn output_pins_its_field_numbers() {
        let line = Output {
            digest: vec![0xcd; 2],
            kind: Some(output::Kind::Line(Line {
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

        let end = Output {
            digest: vec![0xcd; 2],
            kind: Some(output::Kind::End(End {})),
        };
        assert_eq!(end.encode_to_vec(), [0x0a, 2, 0xcd, 0xcd, 0x1a, 0]);
    }

    // Every field of the message a host's narinfo is rendered from, so a
    // renumbering cannot silently move a signature into a reference or a size
    // into a name.
    #[test]
    fn path_info_pins_its_field_numbers() {
        let info = PathInfo {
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
        assert_eq!(info.blob().unwrap(), [0x0b; 32]);
    }

    // A blob address is 32 bytes and every other length names no blob, with
    // the store hash of the PathInfo that carried it.
    #[test]
    fn blob_address_of_any_other_length_names_no_blob() {
        for wrong in [0, 31, 33, 64] {
            let info = PathInfo {
                store_hash: "aa".into(),
                blob: vec![0xab; wrong],
                ..PathInfo::default()
            };
            let err = info.blob().unwrap_err().to_string();
            assert!(err.contains("32 bytes"), "{wrong}: {err}");
            assert!(err.contains("`aa`"), "{wrong}: {err}");
        }
    }

    // The growth the open enum buys, and the boundary that makes it safe. A
    // record a later belmont published decodes whole, and reading its outcome
    // is a refusal: it is never mistaken for a state this reader knows. The
    // mandatory zero and the retired `OUTCOME_REFUSED` are refused by the same
    // boundary, so no wire value reaches a reader as an outcome it did not
    // publish.
    #[test]
    fn outcome_this_reader_predates_is_refused_and_never_read_as_a_known_one() {
        let status = Status {
            outcome: 7,
            ..Status::new(&endpoint(1), vec![], status::Outcome::Failed, "")
        };
        let decoded = Status::decode(status.encode_to_vec().as_slice()).unwrap();
        assert_eq!(decoded.outcome, 7);
        let err = status::Outcome::try_from(decoded.outcome)
            .unwrap_err()
            .to_string();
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

    // The content type is the package's full name, the spelling both sides of
    // the log agree on.
    #[test]
    fn topic_carries_one_message_type() {
        assert_eq!(Event::TOPIC, "event");
        assert_eq!(PathInfo::TOPIC, "path-info");
        assert_eq!(Output::TOPIC, "output");

        let ct = content_type::<Event>();
        assert_eq!(ct, "application/x-protobuf; type=belmont.v1.Event");
        assert_eq!(message_name(&ct), Some("belmont.v1.Event"));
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
