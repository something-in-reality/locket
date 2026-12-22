//! The types that locket signs, logs and sends.
//!
//! This crate defines the [`Declaration`](declaration::Declaration), and by it who may call what of
//! the [`Interface`]s that components import and export ([`interface`]);
//! the [`TopicName`]s of the database and the [`Retention`] of each; the [`Caller`] of a
//! request; the database's values and its typed topics ([`database`]); the [`Event`]s of locket's
//! topics ([`certificate`], [`kernel`], [`nix`], [`thing`]); what the edge serves ([`edge`]); the calls
//! that run a program on a host ([`programs`]), and those that seal a file ([`key`]); the requests
//! that native components send each other ([`native`]), and the messages two kernels exchange to
//! carry them ([`wire`]). Each is encoded as postcard on the wire and at rest, and a test next to each
//! pins its [`schema_hash`].
//!
//! The [`Name`]s of lockets, hosts and components, and the ids and seeds that sign the
//! declaration and seal its items, are defined in [`identity`].
//!
//! A request's [`Error`] is `retry` or `reject`, and its text is the chain of an error's sources
//! written on one line by [`Report`].

use std::fmt;
use std::str::FromStr;

pub use postcard_schema::Schema;
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};

pub use declaration::retention;
pub use hostname::Hostname;
pub use identity::{self, Name};
pub use interface::Interface;
pub use report::Report;
pub use topic::{Retention, TopicName};
pub use user::UserName;

/// Returns the name and [`schema_hash`] of each type, one per line, for a test to pin.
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

pub mod certificate;
pub mod database;
pub mod declaration;
pub mod dns;
pub mod edge;
mod hostname;
pub mod interface;
pub mod kernel;
pub mod key;
pub mod native;
pub mod nix;
pub mod programs;
mod report;
pub mod service;
#[cfg(any(test, feature = "test-utils"))]
pub mod test;
pub mod thing;
mod topic;
mod user;
pub mod wire;

/// A call to one function of an interface, and the type of its response.
///
/// Its value is sent as postcard; a stream it carries in either direction uses the wire format.
pub trait Request: Serialize + DeserializeOwned + Schema + Send + 'static {
    /// The interface whose handler receives the request, as a world names it, such as
    /// `locket:kernel/host@3.0.0`.
    const INTERFACE: Interface;
    /// The function of the interface that the request calls.
    const FUNCTION: &'static str;
    /// The handler's response.
    type Response: Serialize + DeserializeOwned + Schema + Send + 'static;
}

/// Who makes a call, as the kernel that delivers it has verified.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize, Schema)]
pub enum Caller {
    /// A component on a host.
    Component(Placement),
    /// A user on a host: whatever runs as that user there.
    User {
        /// The user.
        user: UserName,
        /// The host, whose kernel vouches for the user.
        host: Name,
    },
    /// Whoever holds the locket's key, with which they call a host directly: to log in to one that
    /// no other way leads to, and to hand one its declaration. No event is theirs, so
    /// `locket:database` has no case for it.
    Holder,
}

impl Caller {
    /// Returns the component and its host if the caller is a component, otherwise `None`.
    pub fn placement(&self) -> Option<&Placement> {
        match self {
            Caller::Component(placement) => Some(placement),
            Caller::Holder | Caller::User { .. } => None,
        }
    }

    /// Returns the host the caller is on, or `None` for the holder of the locket's key.
    pub fn host(&self) -> Option<&Name> {
        match self {
            Caller::Component(Placement { host, .. }) | Caller::User { host, .. } => Some(host),
            Caller::Holder => None,
        }
    }
}

/// The text of [`Caller::Holder`].
const HOLDER: &str = "locket-key";

impl fmt::Display for Caller {
    /// Writes the caller, as `component:database@exeter`, `user:alice@laptop` or `locket-key`.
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

    /// Parses a caller in the form written by [`Display`](fmt::Display).
    ///
    /// # Errors
    ///
    /// Returns [`ParseError`] if the text is not a caller.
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

/// The settings that the kernel passes to every component in addition to its own, through
/// `wasi:config`.
pub mod setting {
    /// The name of the host that the component runs on.
    pub const HOST: &str = "host";
    /// The locket's name.
    pub const LOCKET: &str = "locket";
    /// The locket's id as 64 hexadecimal digits: the public key that verifies its declarations.
    pub const LOCKET_ID: &str = "locket-id";
    /// The DNS name at which the locket's relay is served. Set only on the hosts of a locket that
    /// configures a relay.
    pub const RELAY: &str = "relay";
    /// The path on the host of the component's directory `/state`, at which the programs it runs
    /// read its files. Set only on a host, for a component that has that directory.
    pub const STATE: &str = "state";
    /// Set, to `true`, where a maker only says what it would make: it finds what the log says was
    /// last found, and makes nothing.
    pub const REHEARSAL: &str = "rehearsal";
    /// The token of a vendor's accounts, from the vendor's sealed `token.secret`: an item of the
    /// component that makes them, and a setting of one that the command's own kernel runs.
    pub const TOKEN: &str = "token";

    /// Returns whether `name` is a setting that the kernel provides, which no file configures.
    pub fn is_kernels(name: &str) -> bool {
        matches!(name, HOST | LOCKET | LOCKET_ID | REHEARSAL | RELAY | STATE)
    }
}

/// A component on one of its hosts.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize, Schema)]
pub struct Placement {
    /// The component's name in the declaration.
    pub component: Name,
    /// The host that it runs on.
    pub host: Name,
}

/// The reason a request has no response: the `error` of `locket:kernel/types`, which every
/// binding of the WIT takes as this type.
///
/// [`Error::Retry`] tells the caller that the same request may succeed later; a caller that retries
/// does so with backoff. [`Error::Reject`] tells it that the request fails for good.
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
    /// The request may be sent again later: its handler is restarting, unreachable or busy.
    #[error("{0}")]
    #[cfg_attr(feature = "wasmtime", component(name = "retry"))]
    Retry(String),
    /// The request is rejected permanently: the declaration does not admit the caller, or its
    /// handler rejects it.
    #[error("{0}")]
    #[cfg_attr(feature = "wasmtime", component(name = "reject"))]
    Reject(String),
}

include!(concat!(env!("OUT_DIR"), "/error.rs"));

impl Error {
    /// Returns whether the request may succeed if sent again, which is the case for
    /// [`Error::Retry`].
    #[must_use]
    pub fn is_transient(&self) -> bool {
        matches!(self, Error::Retry(_))
    }
}

/// An error that is classified once, where its cause is detected, by whether the failed
/// operation may succeed if repeated unchanged.
///
/// A request returns such an error as its [`Report`]: [`Error::Retry`] if it is transient, and
/// [`Error::Reject`] otherwise.
pub trait Transient: std::error::Error + 'static {
    /// Returns whether the failed operation may succeed if repeated unchanged.
    fn is_transient(&self) -> bool;
}

impl<E: Transient> From<E> for Error {
    /// Returns `error` as a request returns it: its report, as [`Error::Retry`] if it is
    /// transient, and as [`Error::Reject`] otherwise.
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
    /// A value that does not decode is rejected permanently.
    fn is_transient(&self) -> bool {
        false
    }
}

impl Transient for std::io::Error {
    /// An operation is transient if it may succeed when attempted again: it was interrupted,
    /// would have blocked or timed out, or found the disk full, a quota exceeded or a resource
    /// busy. A missing file, a refused permission and invalid data fail again.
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
    /// An I/O error is transient where an [`std::io::Error`] of its kind is. A name, an id, a
    /// key, a seal or a signature that `identity` rejects is rejected permanently.
    fn is_transient(&self) -> bool {
        match self {
            identity::Error::Io(error) => error.is_transient(),
            identity::Error::Value { .. }
            | identity::Error::Seed { .. }
            | identity::Error::Hex
            | identity::Error::Mnemonic(_)
            | identity::Error::Open
            | identity::Error::Signature
            | identity::Error::Version { .. }
            | identity::Error::Level { .. }
            | identity::Error::Decode { .. } => false,
        }
    }
}

/// An error returned when text does not parse as the expected value. Every `FromStr`
/// implementation in this crate returns it.
#[derive(Debug, thiserror::Error)]
#[error("invalid {expected}: `{found}`")]
pub struct ParseError {
    expected: &'static str,
    found: String,
    #[source]
    source: Option<Box<dyn std::error::Error + Send + Sync>>,
}

impl ParseError {
    /// Returns the error for `found`, which is not a valid `expected`. `expected` names the type,
    /// and its grammar if it has one.
    pub fn new(expected: &'static str, found: impl Into<String>) -> ParseError {
        ParseError {
            expected,
            found: found.into(),
            source: None,
        }
    }

    /// Returns what the text names: its type, and its grammar if it has one.
    #[must_use]
    pub fn expected(&self) -> &'static str {
        self.expected
    }

    /// Returns the text that does not parse.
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
    /// Text that does not parse is rejected permanently.
    fn is_transient(&self) -> bool {
        false
    }
}

/// A response, or the reason there is none.
pub type Result<T, E = Error> = std::result::Result<T, E>;

/// An event of one of locket's topics, and the type of its key.
///
/// The value of an event in the database is its postcard encoding. A topic's name includes its
/// major version, so an event with a changed shape is published on a new topic. A test next to each
/// event pins its [`schema_hash`].
pub trait Event: Serialize + DeserializeOwned + Schema {
    /// The topic, by name and major version, such as `locket.thing.v1`.
    const TOPIC: TopicName;

    /// The key under which the topic keeps its latest event: a type written and parsed as a
    /// string through `Display` and `FromStr`, or `()` if the topic's events have no key.
    type Key;

    /// Returns the event's key.
    fn key(&self) -> Self::Key;
}

/// Returns the postcard encoding of `value`.
///
/// # Panics
///
/// Panics if `value`'s `Serialize` implementation fails, or serializes a sequence or a map
/// of unknown length.
pub fn encode<T: Serialize + ?Sized>(value: &T) -> Vec<u8> {
    postcard::to_allocvec(value).expect("postcard encodes to a vector")
}

/// Decodes a value from its postcard encoding in `bytes`.
///
/// # Errors
///
/// Returns postcard's error if `bytes` is not the postcard encoding of a `T`, and
/// [`postcard::Error::DeserializeBadEncoding`] if bytes follow the encoded value.
pub fn decode<T: DeserializeOwned>(bytes: &[u8]) -> Result<T, postcard::Error> {
    let (value, rest) = postcard::take_from_bytes(bytes)?;
    if !rest.is_empty() {
        return Err(postcard::Error::DeserializeBadEncoding);
    }
    Ok(value)
}

/// Returns the structural hash of `T`, computed from the names and types of its fields, in order.
///
/// A test next to each event and each native request pins its hash, so a change of shape fails a
/// test until the major version of the topic or the interface is also changed.
pub const fn schema_hash<T: Schema + ?Sized>() -> [u8; 8] {
    postcard_schema::key::Key::for_path::<T>("").to_bytes()
}

#[cfg(test)]
mod tests {
    use std::assert_matches;

    use expect_test::expect;
    use proptest::prelude::*;

    use super::*;
    use crate::declaration::Envelope;
    use crate::test::{CLOUD, SITE};

    /// Checks that `event` decodes from its encoding as itself.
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
            thing in any::<thing::Thing>(),
            status in any::<kernel::Status>(),
            certificate in any::<certificate::Certificate>(),
        ) {
            round_trips(&envelope)?;
            round_trips(&thing)?;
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
            user: "alice".parse().expect("a user"),
            host: CLOUD,
        };
        assert_eq!(user.to_string(), "user:alice@cloud");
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
        let status = test::status(&test::declaration(), &CLOUD);
        let bytes = [encode(&status), vec![0]].concat();
        let read = decode::<kernel::Status>(&bytes);
        assert_eq!(read, Err(postcard::Error::DeserializeBadEncoding));
    }

    /// The wit-bindgen types of the interfaces whose types the crate's build script reuses.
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
                user: "alice".parse().expect("a user"),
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
                user: "alice".to_owned(),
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
