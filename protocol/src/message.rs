//! The four log messages and their envelope: every fact rides the log as
//! protobuf bytes under a content type naming the message.

use anyhow::{Context, Result};
use iroh_base::EndpointId;

pub use crate::wire::status::Outcome;
pub use crate::wire::{Build, Deploy, PathInfo, Status, Topology};

/// The build-instruction topic; the builder consumes it.
pub const BUILD: &str = "build";
/// The instruction topic; each member folds the Deploys naming its host.
pub const DEPLOY: &str = "deploy";
/// The outcome topic; anything observing deploys consumes it.
pub const STATUS: &str = "status";
/// The closure-fact topic: one [`PathInfo`] per store path the builder
/// ingests; every member's store module folds it into its index.
pub const CLOSURE: &str = "closure";

/// The platform's own topics — the deploy plane's four, reserved by name.
/// A guest's grant reaches none of them: the runtime's send gate refuses
/// these names whatever an app manifest asks for, so an app cannot publish
/// where the plane's facts live.
pub const TOPICS: [&str; 4] = [BUILD, DEPLOY, STATUS, CLOSURE];

/// A log payload: a protobuf message whose type name rides the event as its
/// content type — the one encoding for everything on the log.
pub trait Payload: prost::Message + prost::Name + Default {}
impl<T: prost::Message + prost::Name + Default> Payload for T {}

/// The content type an `M` rides under.
pub fn content_type<M: prost::Name>() -> String {
    content_type_for(&M::full_name())
}

/// The one payload encoding on the log: the content type names the protobuf
/// message. Kept string-first for the floor that relays foreign payloads
/// (wasi:messaging) verbatim; [`content_type`] is the typed front.
pub fn content_type_for(full_name: &str) -> String {
    format!("application/x-protobuf; type={full_name}")
}

/// [`content_type_for`] read backwards: the message a content type names, or
/// `None` when it names none. The name ends where the media type's next
/// parameter begins, so a payload that arrives carrying more of them — the
/// floor relays foreign content types verbatim — still names its message.
pub fn message_name(content_type: &str) -> Option<&str> {
    let name = content_type.split_once("type=")?.1;
    Some(name.split(';').next().unwrap_or(name).trim())
}

impl Status {
    /// The fact that `host` acted on its instruction — the constructor is how
    /// an outcome never rides as `OUTCOME_UNSPECIFIED`.
    pub fn of(
        host: impl Into<String>,
        closure: impl Into<String>,
        outcome: Outcome,
        detail: impl Into<String>,
    ) -> Self {
        Status {
            host: host.into(),
            closure: closure.into(),
            detail: detail.into(),
            outcome: outcome.into(),
        }
    }
}

impl Topology {
    /// The topology `palm release` derives: where the services are, as the
    /// values every member's config is rendered with.
    pub fn of(log: &[EndpointId], object: &[EndpointId]) -> Self {
        let bytes = |ids: &[EndpointId]| ids.iter().map(|id| id.as_bytes().to_vec()).collect();
        Topology {
            log: bytes(log),
            object: bytes(object),
        }
    }

    /// The log hosts' endpoints, parsed.
    pub fn log_endpoints(&self) -> Result<Vec<EndpointId>> {
        endpoints("log", &self.log)
    }

    /// The object holders' endpoints, parsed.
    pub fn object_endpoints(&self) -> Result<Vec<EndpointId>> {
        endpoints("object", &self.object)
    }
}

fn endpoints(field: &str, raw: &[Vec<u8>]) -> Result<Vec<EndpointId>> {
    raw.iter()
        .map(|bytes| endpoint_id(bytes).with_context(|| format!("in the `{field}` endpoints")))
        .collect()
}

/// An endpoint id off the wire: 32 bytes that are an ed25519 public key.
pub(crate) fn endpoint_id(bytes: &[u8]) -> Result<EndpointId> {
    let bytes: &[u8; 32] = bytes
        .try_into()
        .with_context(|| format!("an endpoint id is 32 bytes, not {}", bytes.len()))?;
    EndpointId::from_bytes(bytes).context("not an ed25519 public key")
}

#[cfg(test)]
mod tests {
    use prost::Message;

    use super::*;

    fn endpoint(n: u8) -> EndpointId {
        iroh_base::SecretKey::from_bytes(&[n; 32]).public()
    }

    #[test]
    fn a_build_survives_the_wire() {
        let build = Build {
            revision: "abc123".into(),
            topology: Some(Topology::of(&[endpoint(1)], &[endpoint(2), endpoint(3)])),
        };
        let decoded = Build::decode(build.encode_to_vec().as_slice()).unwrap();
        assert_eq!(decoded, build);
        let topology = decoded.topology.unwrap();
        assert_eq!(topology.log_endpoints().unwrap(), vec![endpoint(1)]);
        assert_eq!(
            topology.object_endpoints().unwrap(),
            vec![endpoint(2), endpoint(3)]
        );
    }

    #[test]
    fn a_mangled_endpoint_is_refused_with_its_field_named() {
        let topology = Topology {
            log: vec![vec![7; 31]],
            object: vec![],
        };
        let err = format!("{:#}", topology.log_endpoints().unwrap_err());
        assert!(err.contains("`log`"), "{err}");
        assert!(err.contains("32 bytes, not 31"), "{err}");
    }

    /// The numbering, spelled out: 3 carried the retired `ok` and stays
    /// retired — the outcome took the next number, and no byte of a Status
    /// ever lands on the old tag again.
    #[test]
    fn a_status_encodes_past_the_retired_bool() {
        let status = Status::of(
            "dev-3",
            "/nix/store/0-toplevel",
            Outcome::Switched,
            "switched",
        );
        let mut expected = Vec::new();
        expected.extend_from_slice(&[0x0a, 5]); // 1: host
        expected.extend_from_slice(b"dev-3");
        expected.extend_from_slice(&[0x12, 21]); // 2: closure
        expected.extend_from_slice(b"/nix/store/0-toplevel");
        expected.extend_from_slice(&[0x22, 8]); // 4: detail — 3 is retired
        expected.extend_from_slice(b"switched");
        expected.extend_from_slice(&[0x28, 1]); // 5: outcome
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

    /// The instruction's tags, spelled out. A renumbering — a `reserved 3;`
    /// and a fresh number for `revision` — passes every same-schema
    /// round-trip in this file and deploys daemons that decode `revision =
    /// ""`, which the builder reads as "never built" for every host forever.
    #[test]
    fn a_deploy_pins_its_field_numbers() {
        let deploy = Deploy {
            host: "dev-3".into(),
            closure: "/nix/store/0-toplevel".into(),
            revision: "abc123".into(),
            topology: Some(Topology {
                log: vec![vec![0xab; 32]],
                object: vec![],
            }),
        };
        let mut expected = Vec::new();
        expected.extend_from_slice(&[0x0a, 5]); // 1: host
        expected.extend_from_slice(b"dev-3");
        expected.extend_from_slice(&[0x12, 21]); // 2: closure
        expected.extend_from_slice(b"/nix/store/0-toplevel");
        expected.extend_from_slice(&[0x1a, 6]); // 3: revision
        expected.extend_from_slice(b"abc123");
        expected.extend_from_slice(&[0x22, 34]); // 4: topology
        expected.extend_from_slice(&[0x0a, 32]);
        expected.extend_from_slice(&[0xab; 32]);
        assert_eq!(deploy.encode_to_vec(), expected);
    }

    /// The build instruction's tags, spelled out.
    #[test]
    fn a_build_pins_its_field_numbers() {
        let build = Build {
            revision: "abc123".into(),
            topology: Some(Topology {
                log: vec![vec![0xab; 32]],
                object: vec![],
            }),
        };
        let mut expected = Vec::new();
        expected.extend_from_slice(&[0x0a, 6]); // 1: revision
        expected.extend_from_slice(b"abc123");
        expected.extend_from_slice(&[0x12, 34]); // 2: topology
        expected.extend_from_slice(&[0x0a, 32]);
        expected.extend_from_slice(&[0xab; 32]);
        assert_eq!(build.encode_to_vec(), expected);
    }

    /// The closure fact's tags, spelled out — every field of the one message
    /// a member's narinfo is rendered from, so a renumbering cannot silently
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
            ..Status::of("dev-3", "/nix/store/0-toplevel", Outcome::Failed, "")
        };
        let decoded = Status::decode(status.encode_to_vec().as_slice()).unwrap();
        assert_eq!(decoded.outcome(), Outcome::Unspecified);
        assert_eq!(decoded.outcome, 7);
    }

    /// The content type is the package's full name — the spelling both sides
    /// of the log agree on.
    #[test]
    fn the_content_type_names_the_belmont_package() {
        let ct = content_type::<Build>();
        assert_eq!(ct, "application/x-protobuf; type=belmont.v1.Build");
        assert_eq!(message_name(&ct), Some("belmont.v1.Build"));
        assert_eq!(
            message_name("application/x-protobuf; type=belmont.v1.Build; charset=utf-8"),
            Some("belmont.v1.Build")
        );
        assert_eq!(message_name("application/json"), None);
    }
}
