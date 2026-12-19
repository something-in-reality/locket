//! The types that locket signs, logs and sends.
//!
//! This crate defines the [`Declaration`] and the routes derived from it;
//! the [`TopicName`]s of the database and the [`Retention`] of each; the [`Principal`] of a
//! request; the database's values and its typed topics ([`database`]); the [`Event`]s of locket's
//! topics ([`certificate`], [`kernel`], [`nix`]); what the edges serve ([`edge`]); the requests
//! that native components send each other ([`native`]), and the messages two kernels exchange to
//! carry them ([`wire`]); the remote shell's request ([`shell`]); a host's sealed files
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

pub use hostname::Hostname;
pub use identity::{self, Name};
pub use report::Report;
pub use topic::{Retention, TopicName};

use declaration::{Declaration, Envelope};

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
pub mod edge;
mod hostname;
pub mod kernel;
pub mod native;
pub mod nix;
pub mod provider;
mod report;
pub mod secrets;
pub mod shell;
#[cfg(any(test, feature = "test-utils"))]
pub mod test;
mod topic;
pub mod wire;

/// The interfaces of locket's WIT root, each as a world names it, with its version: a module
/// for each package, with a constant for each of its interfaces, generated from the WIT.
pub mod interface {
    include!(concat!(env!("OUT_DIR"), "/interface.rs"));
}

/// A call to one function of an interface, and the type of its response.
///
/// Its value is sent as postcard; a stream it carries in either direction uses the wire format.
pub trait Request: Serialize + DeserializeOwned + Schema + Send + 'static {
    /// The interface whose handler receives the request, as a world names it, such as
    /// `locket:kernel/kernel@2.0.0`.
    const INTERFACE: &'static str;
    /// The function of the interface that the request calls.
    const FUNCTION: &'static str;
    /// The handler's response.
    type Response: Serialize + DeserializeOwned + Schema + Send + 'static;
}

/// The sender of a request, as verified by the kernel that delivers it.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize, Schema)]
pub enum Principal {
    /// A component at its site: on a host, or at the operator's site, in the command's kernel.
    Component(Placement),
    /// The operator: the command itself. In the command's kernel, its own component `kernel`,
    /// which sends the command's requests, and the command's client of the database; to any other
    /// kernel, a request from the locket's key whose sender is `kernel`.
    Operator,
}

impl Principal {
    /// Returns the component and its site if the principal is a component, otherwise `None`.
    pub fn placement(&self) -> Option<&Placement> {
        match self {
            Principal::Component(placement) => Some(placement),
            Principal::Operator => None,
        }
    }
}

impl fmt::Display for Principal {
    /// Writes the principal, as `component:database@exeter`, `component:edge@operator` or
    /// `operator`.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Principal::Component(placement) => {
                write!(f, "component:{}@{}", placement.component, placement.site)
            }
            Principal::Operator => f.write_str("operator"),
        }
    }
}

impl FromStr for Principal {
    type Err = ParseError;

    /// Parses a principal in the form written by [`Display`](fmt::Display).
    ///
    /// # Errors
    ///
    /// Returns [`ParseError`] if the text is not a principal.
    fn from_str(s: &str) -> Result<Principal, ParseError> {
        let invalid =
            || ParseError::new("principal: `component:<component>@<site>` or `operator`", s);
        Ok(match s.split_once(':') {
            None if s == "operator" => Principal::Operator,
            Some(("component", placement)) => {
                let (component, site) = placement.split_once('@').ok_or_else(invalid)?;
                Principal::Component(Placement {
                    component: component
                        .parse()
                        .map_err(|error| invalid().with_source(error))?,
                    site: site.parse().map_err(|error| invalid().with_source(error))?,
                })
            }
            _ => return Err(invalid()),
        })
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
    /// read its files. Set only on a host, for a component with the grant `state`.
    pub const STATE: &str = "state";

    /// Returns whether `name` is a setting that the kernel provides, which no file configures.
    pub fn is_kernels(name: &str) -> bool {
        matches!(name, HOST | LOCKET | LOCKET_ID | RELAY | STATE)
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

/// The name of the operator's site, [`Site::Operator`], in a principal's text and in the path of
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
    /// The request is rejected permanently: no route allows it, or its handler rejects it.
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

impl Transient for identity::Error {
    /// An I/O error is transient if its kind is: an interrupted, blocked, timed-out or busy
    /// operation. A name, an id, a key, a seal or a signature that `identity` rejects is rejected
    /// permanently.
    fn is_transient(&self) -> bool {
        use std::io::ErrorKind;

        match self {
            identity::Error::Io(error) => matches!(
                error.kind(),
                ErrorKind::Interrupted
                    | ErrorKind::WouldBlock
                    | ErrorKind::TimedOut
                    | ErrorKind::ResourceBusy
            ),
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

    /// Returns the error with `source`, the error for a part of the text.
    #[must_use]
    pub fn with_source(self, source: impl std::error::Error + Send + Sync + 'static) -> ParseError {
        ParseError {
            source: Some(Box::new(source)),
            ..self
        }
    }

    /// Returns the description of the expected value.
    pub fn expected(&self) -> &'static str {
        self.expected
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
/// The value of an event in the database is its postcard encoding. A topic's name includes its major
/// version, so an event with a changed shape is published on a new topic. A test next to each
/// event pins its [`schema_hash`].
pub trait Event: Serialize + DeserializeOwned + Schema {
    /// The topic, by name and major version, such as `locket.build.v3`.
    const TOPIC: TopicName;

    /// The key under which the topic keeps its latest event: a type written and parsed as a
    /// string through `Display` and `FromStr`, or `()` if the topic's events have no key.
    type Key;

    /// Returns the event's key.
    fn key(&self) -> Self::Key;

    /// Returns whether `declaration` allows a component on `host` to write `key`. For locket's
    /// own topics, the database appends a component's put only if this returns `true`. By default any
    /// host may write, and only the grant of the topic decides.
    fn writes(declaration: &Declaration, host: &Name, key: &Self::Key) -> bool {
        let _ = (declaration, host, key);
        true
    }
}

/// The retention period, in seconds, of a topic with a periodic retention: thirty days.
const PERIOD: u64 = 30 * 24 * 60 * 60;

/// The lifetime, in seconds, of a certificate issued by an ACME CA: ninety days.
/// `locket.certificate.v4` keeps an event for this long.
const LIFETIME: u64 = 90 * 24 * 60 * 60;

/// Returns whether the declaration allows a put of the key and the value, or the removal of the
/// key if there is no value, by a component on the host, or by the operator if there is no host.
/// A value must be the postcard encoding of the topic's event, and the key must be that event's
/// key, or none for an event without one. A component's key must parse as the event's key and be
/// allowed by [`Event::writes`]; the operator may write any key.
type Writes = fn(&Declaration, Option<&Name>, Option<&str>, Option<&[u8]>) -> bool;

/// One of locket's own topics: its retention, and who may write each key.
struct Own {
    topic: TopicName,
    retention: Retention,
    writes: Writes,
}

impl Own {
    /// Returns the topic of `E`, with `retention` and keys of type `E::Key`.
    fn keyed<E: Event>(retention: Retention) -> Own
    where
        E::Key: FromStr + fmt::Display,
    {
        Own {
            topic: E::TOPIC,
            retention,
            writes: |declaration, host, key, value| {
                let Some(key) = key else {
                    return false;
                };
                let valued =
                    |value| decode::<E>(value).is_ok_and(|event| event.key().to_string() == key);
                value.is_none_or(valued)
                    && host.is_none_or(|host| {
                        (key.parse()).is_ok_and(|key| E::writes(declaration, host, &key))
                    })
            },
        }
    }

    /// Returns the topic of `E`, whose events have no key.
    fn keyless<E: Event<Key = ()>>(retention: Retention) -> Own {
        Own {
            topic: E::TOPIC,
            retention,
            writes: |declaration, host, key, value| {
                key.is_none()
                    && value.is_none_or(|value| decode::<E>(value).is_ok())
                    && host.is_none_or(|host| E::writes(declaration, host, &()))
            },
        }
    }
}

/// Returns each of locket's own topics.
fn own() -> [Own; 7] {
    [
        Own::keyless::<Envelope>(Retention::Forever),
        Own::keyed::<nix::Build>(Retention::Period(PERIOD)),
        Own::keyed::<nix::Switch>(Retention::Period(PERIOD)),
        Own::keyed::<kernel::Status>(Retention::Compact),
        Own::keyless::<kernel::Diagnostic>(Retention::Period(PERIOD)),
        Own::keyed::<certificate::Certificate>(Retention::Period(LIFETIME)),
        Own::keyed::<certificate::Order>(Retention::Compact),
    ]
}

/// Returns each of locket's own topics with its retention.
pub fn retention() -> [(TopicName, Retention); 7] {
    own().map(|own| (own.topic, own.retention))
}

/// Returns whether `declaration` allows `put` by `principal`. For one of locket's own topics, the
/// topic's [`Own::writes`] decides for the operator and for a component on a host, by its host;
/// a component at the operator's site has no host, so it writes none of their keys. A put to any
/// other topic is allowed.
fn writes<B>(declaration: &Declaration, principal: &Principal, put: &database::Put<B>) -> bool {
    let mut own = own().into_iter();
    let Some(own) = own.find(|own| own.topic == put.topic) else {
        return true;
    };
    let host = match principal {
        Principal::Operator => None,
        Principal::Component(placement) => match &placement.site {
            Site::Host(host) => Some(host),
            Site::Operator => return false,
        },
    };
    (own.writes)(declaration, host, put.key.as_deref(), put.value.as_deref())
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
            order in any::<certificate::Order>(),
        ) {
            round_trips(&envelope)?;
            round_trips(&build)?;
            round_trips(&switch)?;
            round_trips(&status)?;
            round_trips(&diagnostic)?;
            round_trips(&certificate)?;
            round_trips(&order)?;
        }
    }

    #[test]
    fn a_principal_round_trips_through_its_text() {
        let placed = |site| {
            Principal::Component(Placement {
                component: SITE,
                site,
            })
        };
        let (hosted, operators) = (placed(Site::Host(CLOUD)), placed(Site::Operator));
        assert_eq!(operators.to_string(), "component:site@operator");
        for principal in [hosted, operators, Principal::Operator] {
            let read = principal.to_string().parse::<Principal>();
            assert_eq!(read.expect("a principal's text"), principal);
        }
        for refused in ["component:x", "component:x@", "Operator", "anonymous"] {
            assert_matches!(refused.parse::<Principal>(), Err(ParseError { .. }));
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

        let parsed = || "Operator".parse::<Principal>().expect_err("no principal");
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
                    import locket:nix/cache@4.0.0;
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
            Principal a383eba85c7cb352
            Placement 3fbf99a603d6c84c
            Site 1df5d9d587ca7064
            Error 85f31568386043f4
        "#]]
        .assert_eq(&schemas!(Principal, Placement, Site, Error));
    }
}
