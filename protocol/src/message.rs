//! The log's three messages: every fact is carried on the log as protobuf
//! bytes under a content type naming the message, on the one topic its type
//! binds.

use anyhow::{Context, Result};
use iroh_base::EndpointId;

pub use crate::wire::status::Outcome;
pub use crate::wire::{
    App, Build, Deploy, End, Event, Head, Line, Output, PathInfo, Refusal, Secret, Status, Stream,
    Topology, build, event, output,
};

/// A message the log carries, and the topic that carries it.
///
/// One topic carries one message type: a topic is a subscription, so
/// everything in it is downloaded by everyone who reads it. Families that
/// need one order share a topic by sharing a sum — [`Event`] is that sum.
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

/// The fleet's own facts — Head, Build, Deploy, Status and Refusal in one
/// order.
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
/// name merely ends in `type` — or one whose value spells `type=` — names
/// nothing.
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
    pub fn endpoint(&self) -> Result<EndpointId> {
        endpoint_id(&self.endpoint)
    }
}

impl Deploy {
    /// Returns the host this desired state is for.
    pub fn endpoint(&self) -> Result<EndpointId> {
        endpoint_id(&self.endpoint)
    }
}

impl Status {
    /// Returns the fact that `endpoint` acted on the Deploy `digest` names.
    ///
    /// Taking the outcome as an [`Outcome`] is how one is never published as
    /// `OUTCOME_UNSPECIFIED`.
    #[must_use]
    pub fn new(
        endpoint: &EndpointId,
        digest: impl Into<Vec<u8>>,
        outcome: Outcome,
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
    pub fn endpoint(&self) -> Result<EndpointId> {
        endpoint_id(&self.endpoint)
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
    pub fn log_endpoints(&self) -> Result<Vec<EndpointId>> {
        endpoints("log", &self.log)
    }

    /// Returns the object replicas' endpoints, parsed.
    pub fn object_endpoints(&self) -> Result<Vec<EndpointId>> {
        endpoints("object", &self.object)
    }
}

fn endpoints(field: &str, raw: &[Vec<u8>]) -> Result<Vec<EndpointId>> {
    raw.iter()
        .map(|bytes| endpoint_id(bytes).with_context(|| format!("in the `{field}` endpoints")))
        .collect()
}

/// Returns an endpoint id off the wire: 32 bytes that are an ed25519 public
/// key.
///
/// The one reading of every `endpoint` field the log carries.
pub(crate) fn endpoint_id(bytes: &[u8]) -> Result<EndpointId> {
    let bytes: &[u8; 32] = bytes
        .try_into()
        .with_context(|| format!("an endpoint id is 32 bytes, not {}", bytes.len()))?;
    EndpointId::from_bytes(bytes).context("the endpoint id is not an ed25519 public key")
}

#[cfg(test)]
mod tests {
    use prost::Message;

    use super::*;

    fn endpoint(n: u8) -> EndpointId {
        iroh_base::SecretKey::from_bytes(&[n; 32]).public()
    }

    #[test]
    fn a_deploy_survives_the_wire_inside_its_event() {
        let deploy = Deploy {
            endpoint: endpoint(1).as_bytes().to_vec(),
            rev: "abc123".into(),
            digest: vec![0xaa; 32],
            system: "/nix/store/0-toplevel".into(),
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
    fn a_malformed_endpoint_is_refused_with_its_field_named() {
        let topology = Topology {
            log: vec![vec![7; 31]],
            object: vec![],
        };
        let err = format!("{:#}", topology.log_endpoints().unwrap_err());
        assert!(err.contains("`log`"), "{err}");
        assert!(err.contains("32 bytes, not 31"), "{err}");
    }

    /// The sum's tags, spelled out: the five families each take one number,
    /// and an event this reader predates carries no kind at all.
    #[test]
    fn an_event_pins_its_field_numbers() {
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

    /// The refusal's tags, spelled out — the cluster's lock refused at a
    /// revision, and the fact names no cluster because the log is the
    /// cluster's own.
    #[test]
    fn a_refusal_pins_its_field_numbers() {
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

    /// The status fact's tags, spelled out — the endpoint and the digest are
    /// raw bytes, so a renumbering cannot move one into the other.
    #[test]
    fn a_status_pins_its_field_numbers() {
        let status = Status::new(&endpoint(1), vec![0xcd; 2], Outcome::Switched, "switched");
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

    /// The endpoint list's tags, spelled out: 3 carried the retired `relay`
    /// and stays retired, so no byte of a Topology ever lands on it.
    #[test]
    fn a_topology_encodes_past_the_retired_relay() {
        let topology = Topology {
            log: vec![vec![0xab; 32]],
            object: vec![vec![0xcd; 32], vec![0xef; 32]],
        };
        let mut expected = Vec::new();
        expected.extend_from_slice(&[0x0a, 32]); // 1: log
        expected.extend_from_slice(&[0xab; 32]);
        expected.extend_from_slice(&[0x12, 32]); // 2: object — 3 is retired
        expected.extend_from_slice(&[0xcd; 32]);
        expected.extend_from_slice(&[0x12, 32]);
        expected.extend_from_slice(&[0xef; 32]);
        assert_eq!(topology.encode_to_vec(), expected);
    }

    /// The deploy's tags, spelled out: the whole desired state, so a
    /// renumbering cannot move a secret into an app or a digest into a
    /// revision.
    #[test]
    fn a_deploy_pins_its_field_numbers() {
        let deploy = Deploy {
            endpoint: vec![0xab; 32],
            rev: "abc123".into(),
            digest: vec![0xcd; 2],
            system: "/nix/store/0-toplevel".into(),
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
        expected.extend_from_slice(&[0x22, 21]); // 4: system
        expected.extend_from_slice(b"/nix/store/0-toplevel");
        expected.extend_from_slice(&[0x3a, 34]); // 7: topology
        expected.extend_from_slice(&[0x0a, 32]);
        expected.extend_from_slice(&[0xab; 32]);
        assert_eq!(deploy.encode_to_vec(), expected);
    }

    /// The output stream's tags, spelled out: the digest keys every record,
    /// and the terminal record is a kind of its own rather than a line.
    #[test]
    fn an_output_pins_its_field_numbers() {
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

    /// The closure fact's tags, spelled out — every field of the message a
    /// host's narinfo is rendered from, so a renumbering cannot silently
    /// move a signature into a reference or a size into a name.
    #[test]
    fn a_path_info_pins_its_field_numbers() {
        let info = PathInfo {
            store_path: "/nix/store/aa-hi".into(),
            store_hash: "aa".into(),
            nar_hash: "sha256-x".into(),
            nar_size: 300,
            references: vec!["bb-lib".into()],
            signatures: vec!["cluster:s".into()],
            ca: Some("fixed:r".into()),
            blob_hash: "0b".repeat(2),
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
        expected.extend_from_slice(&[0x42, 4]); // 8: blob_hash
        expected.extend_from_slice(b"0b0b");
        assert_eq!(info.encode_to_vec(), expected);
    }

    /// The growth the enum buys: an outcome this reader predates decodes and
    /// reads as unspecified — never an error, never someone else's state.
    #[test]
    fn an_outcome_from_the_future_reads_as_unspecified() {
        let status = Status {
            outcome: 7,
            ..Status::new(&endpoint(1), vec![], Outcome::Failed, "")
        };
        let decoded = Status::decode(status.encode_to_vec().as_slice()).unwrap();
        assert_eq!(decoded.outcome(), Outcome::Unspecified);
        assert_eq!(decoded.outcome, 7);
    }

    /// Each topic carries one message type, and the content type is the
    /// package's full name — the spelling both sides of the log agree on.
    #[test]
    fn a_topic_carries_one_message_type() {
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

    /// The type is one media-type parameter among others, so a name that
    /// merely ends in `type` and a `type=` inside another parameter's quoted
    /// value both read as what they are. A content type is the one check
    /// between a topic and its message, and a crafted one must not walk a
    /// foreign message past it.
    #[test]
    fn a_crafted_content_type_names_the_message_its_type_parameter_names() {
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
