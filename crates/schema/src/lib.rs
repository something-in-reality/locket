//! The types that locket signs, logs and sends.
//!
//! This crate defines the [`Declaration`](declaration::Declaration) and the connections it lists
//! ([`connection`]), between the [`Interface`]s that components import and export ([`interface`]);
//! the [`TopicName`]s of the database and the [`Retention`] of each; the [`Caller`] of a
//! request; the database's values and its typed topics ([`database`]); the [`Event`]s of locket's
//! topics ([`certificate`], [`kernel`], [`nix`], [`thing`]); what the edges serve ([`edge`]); the call
//! that gets a user into a host ([`login`]); the requests
//! that native components send each other ([`native`]), and the messages two kernels exchange to
//! carry them ([`wire`]); a host's sealed files
//! ([`secrets`]); and the values of the provider interfaces ([`provider`]).
//! Each is encoded as postcard on the wire and at rest, and a test next to each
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
pub mod connection;
pub mod database;
pub mod declaration;
pub mod dns;
pub mod edge;
#[cfg(fuzzing)]
pub mod fuzz;
mod hostname;
pub mod interface;
pub mod kernel;
pub mod login;
pub mod native;
pub mod nix;
pub mod provider;
mod report;
pub mod secrets;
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
    /// A component at its site: on a host, or at the operator's site, in the command's kernel.
    Component(Placement),
    /// The operator: the command itself. In the command's kernel, its own component `kernel`,
    /// which sends the command's requests, and the command's client of the database; to any other
    /// kernel, a request from the locket's key whose sender is `kernel`.
    Operator,
    /// A user on a host: whatever runs as that user there.
    User {
        /// The user.
        user: UserName,
        /// The host, whose kernel vouches for the user.
        host: Name,
    },
}

impl Caller {
    /// Returns the component and its site if the caller is a component, otherwise `None`.
    pub fn placement(&self) -> Option<&Placement> {
        match self {
            Caller::Component(placement) => Some(placement),
            Caller::Operator | Caller::User { .. } => None,
        }
    }

    /// Returns the host the caller is on, or `None` at the operator's site.
    pub fn host(&self) -> Option<&Name> {
        match self {
            Caller::Component(placement) => match &placement.site {
                Site::Host(host) => Some(host),
                Site::Operator => None,
            },
            Caller::Operator => None,
            Caller::User { host, .. } => Some(host),
        }
    }
}

impl fmt::Display for Caller {
    /// Writes the caller, as `component:database@exeter`, `component:edge@operator`,
    /// `user:alice@laptop` or `operator`.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Caller::Component(placement) => {
                write!(f, "component:{}@{}", placement.component, placement.site)
            }
            Caller::Operator => f.write_str("operator"),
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
                "caller: `component:<component>@<site>`, `user:<user>@<host>` or `operator`";
            ParseError::new(expected, s)
        };
        if s == "operator" {
            return Ok(Caller::Operator);
        }
        let (kind, placed) = s.split_once(':').ok_or_else(invalid)?;
        let (name, at) = placed.split_once('@').ok_or_else(invalid)?;
        match kind {
            "component" => Ok(Caller::Component(Placement {
                component: (name.parse()).map_err(|error| invalid().with_source(error))?,
                site: at.parse().map_err(|error| invalid().with_source(error))?,
            })),
            "user" => Ok(Caller::User {
                user: (name.parse::<UserName>()).map_err(|error| invalid().with_source(error))?,
                host: (at.parse::<Name>()).map_err(|error| invalid().with_source(error))?,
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
    /// read its files. Set only on a host, for a component connected for that directory.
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

/// A component at one of its sites.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize, Schema)]
pub struct Placement {
    /// The component's name in the declaration.
    pub component: Name,
    /// Where it runs.
    pub site: Site,
}

/// Where a component runs: on a host, or at the operator's site, in the kernel of the command,
/// which runs each component the declaration lists there.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize, Schema)]
pub enum Site {
    /// The host of this name in the declaration.
    Host(Name),
    /// The operator's site.
    Operator,
}

/// The name of the operator's site, [`Site::Operator`], in a caller's text and in the path of
/// the seeds of its components: `operator`. No host has this name.
pub const OPERATOR: Name = Name::from_static("operator");

impl Site {
    /// Returns the site's name: the host's, or [`OPERATOR`]. The seed of a component at the site
    /// is the site's child of the locket's seed by this name, then the component's.
    pub fn name(&self) -> &Name {
        static NAMED: Name = OPERATOR;
        match self {
            Site::Host(host) => host,
            Site::Operator => &NAMED,
        }
    }

    /// Returns the host, or `None` for the operator's site.
    pub fn host(&self) -> Option<&Name> {
        match self {
            Site::Host(host) => Some(host),
            Site::Operator => None,
        }
    }
}

impl fmt::Display for Site {
    /// Writes the site's [`name`](Site::name).
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.name().as_str())
    }
}

impl FromStr for Site {
    type Err = identity::Error;

    /// Parses a site in the form written by [`Display`](fmt::Display): [`OPERATOR`] is the
    /// operator's site, and any other name a host.
    ///
    /// # Errors
    ///
    /// Returns `identity`'s error if the text is not a name.
    fn from_str(s: &str) -> Result<Site, identity::Error> {
        let name: Name = s.parse()?;
        Ok(if name == OPERATOR {
            Site::Operator
        } else {
            Site::Host(name)
        })
    }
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
    /// The request is rejected permanently: the caller is not connected for it, or its handler
    /// rejects it.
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
    /// The topic, by name and major version, such as `locket.build.v3`.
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
            build in any::<nix::Build>(),
            switch in any::<nix::Switch>(),
            status in any::<kernel::Status>(),
            diagnostic in any::<kernel::Diagnostic>(),
            certificate in any::<certificate::Certificate>(),
        ) {
            round_trips(&envelope)?;
            round_trips(&build)?;
            round_trips(&switch)?;
            round_trips(&status)?;
            round_trips(&diagnostic)?;
            round_trips(&certificate)?;
        }
    }

    #[test]
    fn a_caller_round_trips_through_its_text() {
        let placed = |site| {
            Caller::Component(Placement {
                component: SITE,
                site,
            })
        };
        let (hosted, operators) = (placed(Site::Host(CLOUD)), placed(Site::Operator));
        assert_eq!(operators.to_string(), "component:site@operator");
        let user = Caller::User {
            user: "alice".parse().expect("a user"),
            host: CLOUD,
        };
        assert_eq!(user.to_string(), "user:alice@cloud");
        for caller in [hosted, operators, Caller::Operator, user] {
            let read = caller.to_string().parse::<Caller>();
            assert_eq!(read.expect("a caller's text"), caller);
        }
        for refused in ["component:x", "user:x@", "user:X@x", "x:x@x", "Operator"] {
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

        let parsed = || "Operator".parse::<Caller>().expect_err("no caller");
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
                    import locket:nix/cache@4.1.0;
                }
            "#,
            path: ["../locket/wit"],
            additional_derives: [serde::Serialize],
            generate_all,
        });
    }

    // The build script provides `envelope` and `store-path` as `Envelope` and `StorePath`, and
    // each has the same encoding as the wit-bindgen type generated from the WIT.
    #[test]
    fn an_envelope_and_a_store_path_encode_as_their_wit() {
        let path = "/nix/store/0c0xg1fp4f8wg2nfz3dnp5z7jd9ddx0m-hello-2.12.1";
        let store_path: nix::StorePath = path.parse().expect("a store path");
        let system = declaration::System {
            path: store_path.clone(),
            derivation: store_path.clone(),
        };
        let envelope = Envelope {
            serial: 2,
            systems: [(CLOUD, system)].into(),
            format: 1,
            digest: vec![1, 2],
            signature: vec![3],
        };
        let wit_system = wit::locket::kernel::host::System {
            path: path.to_owned(),
            derivation: path.to_owned(),
        };
        let wit = wit::locket::kernel::host::Envelope {
            serial: 2,
            systems: vec![(CLOUD.to_string(), wit_system)],
            format: 1,
            digest: vec![1, 2],
            signature: vec![3],
        };
        assert_eq!(
            postcard::to_allocvec(&envelope),
            postcard::to_allocvec(&wit)
        );
        let wit: wit::locket::nix::cache::StorePath = path.to_owned();
        assert_eq!(
            postcard::to_allocvec(&store_path),
            postcard::to_allocvec(&wit)
        );
    }

    #[test]
    fn schemas() {
        expect![[r#"
            Caller 4e6c02aa09f47f77
            Placement 3fbf99a603d6c84c
            Site 1df5d9d587ca7064
            Error 85f31568386043f4
        "#]]
        .assert_eq(&schemas!(Caller, Placement, Site, Error));
    }
}
