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
    /// The path on the host of the component's `/state`.
    pub const STATE: &str = "state";
    /// The store path of the component's file, which tells its version from every other.
    pub const VERSION: &str = "version";
    /// The token of a provider's accounts: an item of the component that makes them.
    pub const TOKEN: &str = "token";

    pub fn is_kernels(name: &str) -> bool {
        matches!(
            name,
            COMPONENT | HOST | LOCKET | LOCKET_ID | STATE | VERSION
        )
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

/// An event of one of locket's topics.
pub trait Event: Serialize + DeserializeOwned + Schema {
    const TOPIC: TopicName;

    /// Written and parsed as text, or `()` if the topic's events have no key.
    type Key;

    fn key(&self) -> Self::Key;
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
    use crate::declaration::{Declaration, Envelope};
    use crate::test::names::USER;
    use crate::test::{CLOUD, SITE};

    fn round_trips<E: Event + PartialEq + fmt::Debug>(event: &E) -> Result<(), TestCaseError> {
        let decoded = decode::<E>(&encode(event));
        prop_assert_eq!(decoded.as_ref(), Ok(event));
        Ok(())
    }

    proptest! {
        // Each of locket's events decodes from its encoding as itself.
        #[test]
        fn each_event_decodes_from_its_encoding_as_itself(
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
    fn an_event_value_with_bytes_after_it_does_not_decode() {
        let status = test::status(&Declaration::default(), &CLOUD);
        let bytes = [encode(&status), vec![0]].concat();
        let read = decode::<kernel::Status>(&bytes);
        assert_eq!(read, Err(postcard::Error::DeserializeBadEncoding));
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
            signer: Some(declaration::Signer {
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
