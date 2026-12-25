//! The types that locket signs, logs and sends.
//!
//! Each is encoded as postcard on the wire and at rest, and a test next to each pins its
//! [`schema_hash`]. The names, ids and seeds are the crate [`identity`]'s.

use std::fmt;
use std::str::FromStr;

pub use postcard_schema::Schema;
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};

pub use declaration::retention;
pub use hostname::Hostname;
pub use identity::{self, Name, Path};
pub use interface::Interface;
pub use report::Report;
pub use topic::{Retention, TopicName};
pub use user::UserName;

#[cfg(test)]
macro_rules! schemas {
    ($($ty:ty),* $(,)?) => {{
        let mut schemas = String::new();
        $(
            let hash = hex::encode($crate::schema_hash::<$ty>());
            schemas.push_str(&format!("{} {hash}\n", stringify!($ty)));
        )*
        schemas
    }};
}

pub mod backup;
pub mod certificate;
pub mod controller;
pub mod database;
pub mod declaration;
pub mod dns;
mod hostname;
pub mod interface;
pub mod kernel;
pub mod key;
mod known;
pub mod native;
pub mod nix;
pub mod programs;
pub mod proxy;
mod report;
pub mod resource;
pub mod service;
#[cfg(any(test, feature = "test-utils"))]
pub mod test;
mod topic;
pub mod trial;
mod user;
pub mod wire;

/// A call to one function of an interface.
pub trait Request: Serialize + DeserializeOwned + Schema + Send + 'static {
    const INTERFACE: Interface;
    const FUNCTION: &'static str;
    type Response: Serialize + DeserializeOwned + Schema + Send + 'static;
}

/// Who makes a call, as the kernel that delivers it has verified.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize, Schema)]
pub enum Caller {
    Component(Placement),
    /// Whatever runs as that user on the host.
    User {
        user: UserName,
        host: Name,
    },
    /// Whoever holds the locket's key, who logs in to a host that no other way leads to, and hands
    /// one its declaration.
    Holder,
}

impl Caller {
    pub fn placement(&self) -> Option<&Placement> {
        match self {
            Caller::Component(placement) => Some(placement),
            Caller::Holder | Caller::User { .. } => None,
        }
    }

    pub fn host(&self) -> Option<&Name> {
        match self {
            Caller::Component(Placement { host, .. }) | Caller::User { host, .. } => Some(host),
            Caller::Holder => None,
        }
    }
}

const HOLDER: &str = "locket-key";

impl fmt::Display for Caller {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Caller::Component(Placement { component, host }) => {
                write!(f, "component:{component}@{host}")
            }
            Caller::Holder => f.write_str(HOLDER),
            Caller::User { user, host } => write!(f, "user:{user}@{host}"),
        }
    }
}

impl FromStr for Caller {
    type Err = ParseError;

    fn from_str(s: &str) -> Result<Caller, ParseError> {
        let invalid = || {
            let expected =
                "caller: `component:<component>@<host>`, `user:<user>@<host>` or `locket-key`";
            ParseError::new(expected, s)
        };
        if s == HOLDER {
            return Ok(Caller::Holder);
        }
        let (kind, placed) = s.split_once(':').ok_or_else(invalid)?;
        let (name, host) = placed.split_once('@').ok_or_else(invalid)?;
        let host = host
            .parse::<Name>()
            .map_err(|error| invalid().with_source(error))?;
        match kind {
            "component" => Ok(Caller::Component(Placement {
                component: (name.parse()).map_err(|error| invalid().with_source(error))?,
                host,
            })),
            "user" => Ok(Caller::User {
                user: (name.parse::<UserName>()).map_err(|error| invalid().with_source(error))?,
                host,
            }),
            _ => Err(invalid()),
        }
    }
}

/// The settings that the kernel gives every component, in its environment.
pub mod setting {
    /// The component's own name.
    pub const COMPONENT: &str = "component";
    pub const HOST: &str = "host";
    pub const LOCKET: &str = "locket";
    /// The public key that verifies the locket's declarations, as 64 hexadecimal digits.
    pub const LOCKET_ID: &str = "locket-id";
    /// The store path of the component's file, which tells its version from every other.
    pub const VERSION: &str = "version";
    /// The token of a provider's accounts: an item of the component that makes them.
    pub const TOKEN: &str = "token";

    pub fn is_kernels(name: &str) -> bool {
        matches!(name, COMPONENT | HOST | LOCKET | LOCKET_ID | VERSION)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize, Schema)]
pub struct Placement {
    pub component: Name,
    pub host: Name,
}

/// Why a request has no response: the `error` of `locket:kernel/types`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Schema, thiserror::Error)]
#[cfg_attr(
    feature = "wasmtime",
    derive(
        wasmtime::component::ComponentType,
        wasmtime::component::Lift,
        wasmtime::component::Lower
    ),
    component(variant)
)]
pub enum Error {
    /// The request may be sent again later.
    #[error("{0}")]
    #[cfg_attr(feature = "wasmtime", component(name = "retry"))]
    Retry(String),
    /// The same request is always refused.
    #[error("{0}")]
    #[cfg_attr(feature = "wasmtime", component(name = "reject"))]
    Reject(String),
}

include!(concat!(env!("OUT_DIR"), "/error.rs"));

impl Error {
    #[must_use]
    pub fn is_transient(&self) -> bool {
        matches!(self, Error::Retry(_))
    }
}

/// An error that is classified once, where its cause is detected: whether the operation may succeed
/// if it is repeated unchanged.
pub trait Transient: std::error::Error + 'static {
    fn is_transient(&self) -> bool;
}

impl<E: Transient> From<E> for Error {
    fn from(error: E) -> Error {
        let report = Report::new(&error).to_string();
        if error.is_transient() {
            Error::Retry(report)
        } else {
            Error::Reject(report)
        }
    }
}

impl Transient for postcard::Error {
    fn is_transient(&self) -> bool {
        false
    }
}

impl Transient for std::io::Error {
    fn is_transient(&self) -> bool {
        use std::io::ErrorKind;

        matches!(
            self.kind(),
            ErrorKind::Interrupted
                | ErrorKind::WouldBlock
                | ErrorKind::TimedOut
                | ErrorKind::StorageFull
                | ErrorKind::QuotaExceeded
                | ErrorKind::ResourceBusy
        )
    }
}

impl Transient for identity::Error {
    fn is_transient(&self) -> bool {
        match self {
            identity::Error::Io(error) => error.is_transient(),
            identity::Error::Value { .. }
            | identity::Error::Seed { .. }
            | identity::Error::Hex
            | identity::Error::Mnemonic(_)
            | identity::Error::Signature
            | identity::Error::Version { .. }
            | identity::Error::Level { .. }
            | identity::Error::Decode { .. } => false,
        }
    }
}

#[derive(Debug, thiserror::Error)]
#[error("invalid {expected}: `{found}`")]
pub struct ParseError {
    expected: &'static str,
    found: String,
    #[source]
    source: Option<Box<dyn std::error::Error + Send + Sync>>,
}

impl ParseError {
    /// Returns the error for `found`, which is not a valid `expected`.
    pub fn new(expected: &'static str, found: impl Into<String>) -> ParseError {
        ParseError {
            expected,
            found: found.into(),
            source: None,
        }
    }

    #[must_use]
    pub fn expected(&self) -> &'static str {
        self.expected
    }

    #[must_use]
    pub fn found(&self) -> &str {
        &self.found
    }

    /// Returns the error with `source`, the error for a part of the text.
    #[must_use]
    pub fn with_source(self, source: impl std::error::Error + Send + Sync + 'static) -> ParseError {
        ParseError {
            source: Some(Box::new(source)),
            ..self
        }
    }
}

impl Transient for ParseError {
    fn is_transient(&self) -> bool {
        false
    }
}

pub type Result<T, E = Error> = std::result::Result<T, E>;

/// An event of one of locket's topics. It is JSON, and may grow: a release passes over a field that it does
/// not know, and an event that it cannot read counts as none. So a field that is new to a topic is optional.
pub trait Event: Serialize + DeserializeOwned {
    const TOPIC: TopicName;

    /// Written and parsed as text, or [`Infallible`](std::convert::Infallible) if the topic's events have no
    /// key.
    type Key: fmt::Display;

    fn key(&self) -> Option<Self::Key>;
}

/// Returns the postcard encoding of `value`.
pub fn encode<T: Serialize + ?Sized>(value: &T) -> Vec<u8> {
    postcard::to_allocvec(value).expect("postcard encodes to a vector")
}

/// Returns the value whose postcard encoding is all of `bytes`.
pub fn decode<T: DeserializeOwned>(bytes: &[u8]) -> Result<T, postcard::Error> {
    let (value, rest) = postcard::take_from_bytes(bytes)?;
    if !rest.is_empty() {
        return Err(postcard::Error::DeserializeBadEncoding);
    }
    Ok(value)
}

/// Returns the hash of the names and types that `T` is made of.
pub const fn schema_hash<T: Schema + ?Sized>() -> [u8; 8] {
    postcard_schema::key::Key::for_path::<T>("").to_bytes()
}

#[cfg(test)]
mod tests {
    use std::assert_matches;

    use expect_test::expect;
    use proptest::prelude::*;

    use super::*;
    use crate::declaration::{Declaration, Envelope, Signed, Signer};
    use crate::test::names::USER;
    use crate::test::{CLOUD, SITE};

    fn record<E: Event>(event: &E) -> database::Record {
        let database::Put { key, value, file } = database::Put::set(event);
        database::Record {
            position: database::Position::ZERO,
            key,
            value,
            file,
            by: Caller::Holder,
            time: 0,
            cause: None,
        }
    }

    fn round_trips<E: Event + PartialEq + fmt::Debug>(event: &E) -> Result<(), TestCaseError> {
        let record = record(event);
        let read = record.event::<E>().expect("it is read");
        prop_assert_eq!(read.as_ref(), Some(event));
        Ok(())
    }

    proptest! {
        #[test]
        fn each_event_is_read_as_it_is_written(
            envelope in any::<Envelope>(),
            resource in any::<resource::Resource>(),
            status in any::<kernel::Status>(),
            certificate in any::<certificate::Certificate>(),
        ) {
            round_trips(&envelope)?;
            round_trips(&resource)?;
            round_trips(&status)?;
            round_trips(&certificate)?;
        }
    }

    fn shape<E: Event + PartialEq>(event: &E) -> String {
        format!("{} {}", E::TOPIC, test::shape(event))
    }

    // What stands here is in the logs of lockets. A field may be added, and none that an event needs.
    #[test]
    fn the_shape_of_each_event() {
        let at = |name: &str| resource::At {
            place: "example.org".to_owned(),
            name: name.to_owned(),
        };
        let resource = |stage| resource::Resource {
            key: resource::Key {
                host: CLOUD,
                controller: Name::from_static("dns"),
                resource: Some(at("record www.example.org A")),
            },
            serial: 7,
            found: Some("[]".to_owned()),
            ours: true,
            stage,
        };
        let change = resource::Change {
            from: Some("1".to_owned()),
            to: Some("2".to_owned()),
            loses: Some("all".to_owned()),
            restarts: Some("its kernel changes".to_owned()),
        };
        let why = || "no".to_owned();
        let state = |name: &'static str, state| {
            let version = Some(test::path(name));
            (
                Name::from_static(name),
                kernel::Component { version, state },
            )
        };
        let status = kernel::Status {
            host: CLOUD,
            version: "5.0.0".to_owned(),
            serial: Some(7),
            digest: Some(vec![1, 2]),
            components: [
                state("a", kernel::State::Restarting { why: why() }),
                state("b", kernel::State::Replacing { why: Some(why()) }),
                state("c", kernel::State::Running),
            ]
            .into(),
            addresses: ["192.0.2.1".parse().expect("an address")].into(),
        };
        let Signed { envelope, .. } = Signed::draft(&Declaration::default(), None);
        let signer = Signer {
            user: USER.parse().expect("a user"),
            host: CLOUD,
        };
        let envelope = Envelope {
            base: Some(vec![1, 2]),
            digest: vec![3],
            signer: Some(signer),
            signature: vec![4],
            systems: [(CLOUD, test::system("system"))].into(),
            ..envelope
        };
        let shapes = [
            shape(&envelope),
            shape(&status),
            shape(&resource(resource::Stage::Settled)),
            shape(&resource(resource::Stage::Making {
                change: change.clone(),
            })),
            shape(&resource(resource::Stage::Failing {
                change: change.clone(),
                why: why(),
            })),
            shape(&resource(resource::Stage::Refused { change, why: why() })),
            shape(&certificate::Certificate {
                name: test::HOSTNAME,
                chain: "chain".to_owned(),
                key: Some(vec![1, 2]),
            }),
            shape(&service::Failure {
                host: CLOUD,
                unit: "mail.service".to_owned(),
                result: "exit-code".to_owned(),
                times: 1,
                lines: "no".to_owned(),
                cursor: "s=1".to_owned(),
            }),
            shape(&backup::Backup {
                host: CLOUD,
                time: 1,
                files: 2,
                bytes: 3,
                added: 4,
                size: 5,
            }),
        ];
        expect![[r#"
            locket.declaration.v2 {"base":"AQI=","digest":"Aw==","format":1,"serial":1,"signature":"BA==","signer":{"host":"cloud","user":"user"},"systems":{"cloud":{"derivation":"/nix/store/bznfbs3bsr77mya35y7gbrclg1lpa17f-system.drv","path":"/nix/store/0lvfmh0lqs1pdp0mdl56cx02rrrhaqsz-system"}}}
              needs .digest .format .serial .signature .signer.host .signer.user .systems .systems.*.derivation .systems.*.path
            locket.status.v2 {"addresses":["192.0.2.1"],"components":{"a":{"state":{"is":"restarting","why":"no"},"version":"/nix/store/pngxr94kjx5is3f2k0nbllgymjdcg11z-a"},"b":{"state":{"is":"replacing","why":"no"},"version":"/nix/store/h5gxwagzl88cqf88j2gsv1cj4hr041mk-b"},"c":{"state":{"is":"running"},"version":"/nix/store/as1wyxyhdvhnsm97z2xjxmk7izrlpqh1-c"}},"digest":"AQI=","host":"cloud","serial":7,"version":"5.0.0"}
              needs .addresses .components .host .version
            locket.resource.v2 {"found":"[]","key":"cloud/dns/example.org/record www.example.org A","ours":true,"serial":7,"stage":{"is":"settled"}}
              needs .key .ours .serial .stage .stage.is
            locket.resource.v2 {"found":"[]","key":"cloud/dns/example.org/record www.example.org A","ours":true,"serial":7,"stage":{"change":{"from":"1","loses":"all","restarts":"its kernel changes","to":"2"},"is":"making"}}
              needs .key .ours .serial .stage .stage.change .stage.is
            locket.resource.v2 {"found":"[]","key":"cloud/dns/example.org/record www.example.org A","ours":true,"serial":7,"stage":{"change":{"from":"1","loses":"all","restarts":"its kernel changes","to":"2"},"is":"failing","why":"no"}}
              needs .key .ours .serial .stage .stage.change .stage.is .stage.why
            locket.resource.v2 {"found":"[]","key":"cloud/dns/example.org/record www.example.org A","ours":true,"serial":7,"stage":{"change":{"from":"1","loses":"all","restarts":"its kernel changes","to":"2"},"is":"refused","why":"no"}}
              needs .key .ours .serial .stage .stage.change .stage.is .stage.why
            locket.certificate.v2 {"chain":"chain","key":"AQI=","name":"example.org"}
              needs .chain .name
            locket.failure.v2 {"cursor":"s=1","host":"cloud","lines":"no","result":"exit-code","times":1,"unit":"mail.service"}
              needs .cursor .host .lines .result .times .unit
            locket.backup.v2 {"added":4,"bytes":3,"files":2,"host":"cloud","size":5,"time":1}
              needs .added .bytes .files .host .size .time
        "#]].assert_eq(&shapes.concat());
    }

    #[test]
    fn a_word_of_a_later_release_leaves_the_rest_of_an_event() {
        let json = serde_json::json!({ "is": "later", "why": "no" });
        assert_eq!(test::read(&json).ok(), Some(resource::Stage::Unknown));
        assert_eq!(test::read(&json).ok(), Some(kernel::State::Unknown));
    }

    #[test]
    fn a_caller_round_trips_through_its_text() {
        let component = Caller::Component(Placement {
            component: SITE,
            host: CLOUD,
        });
        assert_eq!(component.to_string(), "component:site@cloud");
        let user = Caller::User {
            user: USER.parse().expect("a user"),
            host: CLOUD,
        };
        assert_eq!(user.to_string(), "user:user@cloud");
        for caller in [component, Caller::Holder, user] {
            let read = caller.to_string().parse::<Caller>();
            assert_eq!(read.expect("a caller's text"), caller);
        }
        for refused in ["component:x", "user:x@", "user:X@x", "x:x@x", "Locket-key"] {
            assert_matches!(refused.parse::<Caller>(), Err(ParseError { .. }));
        }
    }

    #[test]
    fn a_transient_error_is_answered_retry_and_any_other_reject_with_its_report() {
        #[derive(Debug, thiserror::Error)]
        #[error("unreached")]
        struct Unreached(#[source] ParseError);

        impl Transient for Unreached {
            fn is_transient(&self) -> bool {
                true
            }
        }

        let parsed = || "Locket-key".parse::<Caller>().expect_err("no caller");
        let report = Report::new(&parsed()).to_string();
        assert_eq!(Error::from(parsed()), Error::Reject(report.clone()));
        let retried = Error::from(Unreached(parsed()));
        assert_eq!(retried, Error::Retry(format!("unreached: {report}")));
        assert_eq!(retried.to_string(), format!("unreached: {report}"));
    }

    #[test]
    fn an_interrupted_read_of_a_key_is_retried_and_a_missing_key_rejected() {
        use std::io::ErrorKind;

        let read = |kind: ErrorKind| Error::from(identity::Error::Io(kind.into()));
        assert_matches!(read(ErrorKind::Interrupted), Error::Retry(_));
        assert_matches!(read(ErrorKind::TimedOut), Error::Retry(_));
        assert_matches!(read(ErrorKind::NotFound), Error::Reject(_));
        assert_matches!(read(ErrorKind::PermissionDenied), Error::Reject(_));
    }

    #[test]
    fn a_value_with_bytes_after_it_does_not_decode() {
        let bytes = [encode(&SITE), vec![0]].concat();
        assert_eq!(
            decode::<Name>(&bytes),
            Err(postcard::Error::DeserializeBadEncoding)
        );
    }

    mod wit {
        wit_bindgen::generate!({
            inline: r#"
                package locket:schema-test;

                world types {
                    import locket:kernel/host@3.0.0;
                }
            "#,
            path: ["../locket/wit"],
            additional_derives: [serde::Serialize],
            generate_all,
        });
    }

    // The build script provides `envelope` as `Envelope`, which has the same encoding as the
    // wit-bindgen type generated from the WIT.
    #[test]
    fn an_envelope_encodes_as_its_wit() {
        let path = "/nix/store/0c0xg1fp4f8wg2nfz3dnp5z7jd9ddx0m-hello-2.12.1";
        let store_path: nix::StorePath = path.parse().expect("a store path");
        let system = declaration::System {
            path: store_path.clone(),
            derivation: store_path,
        };
        let envelope = Envelope {
            serial: 2,
            base: Some(vec![4]),
            systems: [(CLOUD, system)].into(),
            format: 1,
            digest: vec![1, 2],
            signer: Some(Signer {
                user: USER.parse().expect("a user"),
                host: CLOUD,
            }),
            signature: vec![3],
        };
        let wit_system = wit::locket::kernel::host::System {
            path: path.to_owned(),
            derivation: path.to_owned(),
        };
        let wit = wit::locket::kernel::host::Envelope {
            serial: 2,
            base: Some(vec![4]),
            systems: vec![(CLOUD.to_string(), wit_system)],
            format: 1,
            digest: vec![1, 2],
            signer: Some(wit::locket::kernel::host::Signer {
                user: USER.to_owned(),
                host: CLOUD.to_string(),
            }),
            signature: vec![3],
        };
        assert_eq!(
            postcard::to_allocvec(&envelope),
            postcard::to_allocvec(&wit)
        );
    }

    #[test]
    fn schemas() {
        expect![[r#"
            Caller 14cc80e73e0333c4
            Placement 2db939e9575e3023
            Error 85f31568386043f4
        "#]]
        .assert_eq(&schemas!(Caller, Placement, Error));
    }
}
