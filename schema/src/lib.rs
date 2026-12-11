//! What locket signs, logs and sends.
//!
//! The [`Declaration`](declaration::Declaration) and the routes it derives; the [`TopicName`]s of the
//! log and what each [`Retention`]s; the [`Principal`] of a request; the [`Event`]s of locket's topics
//! ([`certificate`], [`kernel`], [`log`], [`nix`], [`object`]); the requests native components send
//! each other ([`native`], [`ssh`]), and what two kernels send to carry them ([`wire`]); and the
//! values of the providers' interfaces ([`provider`]).
//! Each is postcard on the wire and at rest, and a test beside each pins its [`schema_hash`].
//!
//! The [`Name`]s of lockets, hosts and components, and the ids and seeds the declaration is
//! signed with and its settings sealed to, are [`identity`]'s.
//!
//! A request's [`Error`] is `retry` or `reject`, its text an error's sources written on one line
//! by [`Report`].

use std::fmt;
use std::str::FromStr;

pub use postcard_schema::Schema;
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};

pub use hostname::Hostname;
pub use identity::{self, Name};
pub use report::Report;
pub use topic::{Retention, TopicName};

use declaration::{Declaration, Signed};

/// Returns each type's name and [`schema_hash`], one line each, for a test to pin.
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
pub mod declaration;
mod hostname;
pub mod kernel;
pub mod log;
pub mod native;
pub mod nix;
pub mod object;
pub mod provider;
mod report;
pub mod ssh;
#[cfg(any(test, feature = "test-utils"))]
pub mod test;
mod topic;
pub mod wire;

/// The interfaces locket names, each as a world names it, with its version.
pub mod interface {
    /// `wasi:http/handler`: a component that imports it is at the edge, and one that exports it
    /// serves names.
    pub const HTTP_HANDLER: &str = "wasi:http/handler@0.3.2";
    /// `locket:log/log`: the log's two verbs, `append` and `subscribe`. Its exporter is the log.
    pub const LOG: &str = "locket:log/log@1.0.0";
    /// `locket:blobstore/types`: the blobstore interfaces' types.
    pub const BLOBSTORE_TYPES: &str = "locket:blobstore/types@0.2.0";
    /// `locket:blobstore/container`: a container's objects.
    pub const BLOBSTORE_CONTAINER: &str = "locket:blobstore/container@0.2.0";
    /// `locket:blobstore/blobstore`: containers, by name.
    pub const BLOBSTORE: &str = "locket:blobstore/blobstore@0.2.0";
    /// `locket:component/types`: the `error` every request may answer.
    pub const COMPONENT_TYPES: &str = "locket:component/types@1.0.0";
    /// `locket:proc/proc`: runs a program of the host.
    pub const PROC: &str = "locket:proc/proc@1.0.0";
    /// `locket:machine/provider`: a provider of machines.
    pub const MACHINE: &str = "locket:machine/provider@1.0.0";
    /// `locket:dns/provider`: a provider of DNS records.
    pub const DNS: &str = "locket:dns/provider@1.0.0";
    /// `locket:bucket/provider`: a provider of buckets.
    pub const BUCKET: &str = "locket:bucket/provider@1.0.0";
    /// `locket:account/provider`: a provider that holds an account to its file.
    pub const ACCOUNT: &str = "locket:account/provider@1.0.0";
    /// `locket:cost/provider`: a provider that answers what an account cost.
    pub const COST: &str = "locket:cost/provider@1.0.0";
    /// `locket:identity/identity`: the calling component's key, its tokens and its signatures,
    /// which the kernel serves.
    pub const IDENTITY: &str = "locket:identity/identity@1.0.0";
    /// `locket:object/object`: the store of a host of the role `object`.
    pub const OBJECT: &str = crate::object::INTERFACE;
    /// `locket:nix/store`: a nix store, read in nix's export format.
    pub const NIX_STORE: &str = crate::nix::STORE;
    /// `locket:nix/copy`: a nix store that takes store objects in nix's export format.
    pub const NIX_COPY: &str = crate::nix::COPY;
    /// `locket:secrets/opener`: exported by the component that places its host's secrets, which
    /// are its settings.
    pub const OPENER: &str = "locket:secrets/opener@1.0.0";
}

/// Who makes a request, as the kernel that delivers it has verified.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize, Schema)]
pub enum Principal {
    /// A component, on the host named.
    Component(Placement),
    /// The operator: whoever holds the locket's key.
    Operator,
}

impl Principal {
    /// Returns the component the principal is, on its host, where it is one.
    pub fn placement(&self) -> Option<&Placement> {
        match self {
            Principal::Component(placement) => Some(placement),
            Principal::Operator => None,
        }
    }
}

impl fmt::Display for Principal {
    /// Writes the principal: `component:log@exeter`, `operator`.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Principal::Component(placement) => {
                write!(f, "component:{}@{}", placement.component, placement.host)
            }
            Principal::Operator => f.write_str("operator"),
        }
    }
}

impl FromStr for Principal {
    type Err = ParseError;

    /// Parses the principal as [`Display`](fmt::Display) writes it.
    ///
    /// # Errors
    ///
    /// Returns [`ParseError`] for text that is no principal.
    fn from_str(s: &str) -> Result<Principal, ParseError> {
        let invalid =
            || ParseError::new("principal: `component:<component>@<host>` or `operator`", s);
        Ok(match s.split_once(':') {
            None if s == "operator" => Principal::Operator,
            Some(("component", placement)) => {
                let (component, host) = placement.split_once('@').ok_or_else(invalid)?;
                let name = |name: &str| name.parse().map_err(|error| invalid().with_source(error));
                Principal::Component(Placement {
                    component: name(component)?,
                    host: name(host)?,
                })
            }
            _ => return Err(invalid()),
        })
    }
}

/// The settings the kernel gives every component beside its own, through `wasi:config`.
pub mod setting {
    /// The name of the host the component runs on.
    pub const HOST: &str = "host";
    /// The locket's name.
    pub const LOCKET: &str = "locket";
    /// The locket's id, as its 64 hexadecimal digits: the public key its declarations are
    /// signed with.
    pub const LOCKET_ID: &str = "locket-id";
    /// The DNS name the locket's relay is served at: set on a host of a locket that states one.
    pub const RELAY: &str = "relay";

    /// Returns whether `name` is a setting the kernel gives, which no file states.
    pub fn is_kernels(name: &str) -> bool {
        matches!(name, HOST | LOCKET | LOCKET_ID | RELAY)
    }
}

/// A component on one of its hosts.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize, Schema)]
pub struct Placement {
    /// The component's name in the declaration.
    pub component: Name,
    /// The host's name in the declaration.
    pub host: Name,
}

/// Why a request has no response: `locket:component/types`'s `error`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Schema, thiserror::Error)]
pub enum Error {
    /// The request may be sent again later: its handler is restarting, unreachable or busy.
    #[error("{0}")]
    Retry(String),
    /// The request is refused for good: no route allows it, or its handler refuses it.
    #[error("{0}")]
    Reject(String),
}

impl Error {
    /// Returns whether the request may succeed if sent again: it is [`Error::Retry`].
    #[must_use]
    pub fn is_transient(&self) -> bool {
        matches!(self, Error::Retry(_))
    }
}

/// An error classed once, where its cause is seen: whether what failed may succeed if done
/// again as it is.
///
/// A request answers such an error as its [`Report`]: [`Error::Retry`] where it is transient,
/// and [`Error::Reject`] otherwise.
pub trait Transient: std::error::Error + 'static {
    /// Returns whether what failed may succeed if done again as it is.
    fn is_transient(&self) -> bool;
}

impl<E: Transient> From<E> for Error {
    /// Returns `error` as a request answers it: its report, as [`Error::Retry`] where it is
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
    /// A value that does not decode is refused for good.
    fn is_transient(&self) -> bool {
        false
    }
}

impl Transient for identity::Error {
    /// A name, an id or a seal `identity` refuses is refused for good.
    fn is_transient(&self) -> bool {
        false
    }
}

/// Text that does not parse as the value it is read as: the error of each `FromStr` of this
/// crate.
#[derive(Debug, thiserror::Error)]
#[error("invalid {expected}: `{found}`")]
pub struct ParseError {
    expected: &'static str,
    found: String,
    #[source]
    source: Option<Box<dyn std::error::Error + Send + Sync>>,
}

impl ParseError {
    /// Returns the error of `found`, which is not `expected`: the type, and its grammar where it
    /// has one.
    pub fn new(expected: &'static str, found: impl Into<String>) -> ParseError {
        ParseError {
            expected,
            found: found.into(),
            source: None,
        }
    }

    /// Returns the error with `source`, the refusal of a part of the text.
    #[must_use]
    pub fn with_source(self, source: impl std::error::Error + Send + Sync + 'static) -> ParseError {
        ParseError {
            source: Some(Box::new(source)),
            ..self
        }
    }

    /// Returns what the text was read as.
    pub fn expected(&self) -> &'static str {
        self.expected
    }
}

impl Transient for ParseError {
    /// Text that does not parse is refused for good.
    fn is_transient(&self) -> bool {
        false
    }
}

/// A response, or why there is none.
pub type Result<T, E = Error> = std::result::Result<T, E>;

/// An event of one of locket's topics, and the type of its key.
///
/// An event's value in the log is its postcard. A topic's name carries its major version, so an
/// event of a changed shape is published on a new topic; a test beside each event pins its
/// [`schema_hash`].
pub trait Event: Serialize + DeserializeOwned + Schema {
    /// The topic, by name and major version: `locket:build@2`.
    const TOPIC: TopicName;

    /// The key the topic holds its newest event by: a type written and parsed as a string,
    /// through `Display` and `FromStr`, or `()` where the topic's events have no key.
    type Key;

    /// Returns the event's key.
    fn key(&self) -> Self::Key;

    /// Returns whether a component on `host` may write `key`, as `declaration` states: of one of
    /// locket's own topics, the log appends a component's put only where it does. By default
    /// any host may, and the grant of the topic alone decides.
    fn writes(declaration: &Declaration, host: &Name, key: &Self::Key) -> bool {
        let _ = (declaration, host, key);
        true
    }
}

/// The period a topic that keeps a period keeps its events for, in seconds: thirty days.
const PERIOD: u64 = 30 * 24 * 60 * 60;

/// The lifetime of a certificate an ACME CA issues, in seconds: ninety days.
/// `locket:certificate` and `locket:order` keep an event for it.
const LIFETIME: u64 = 90 * 24 * 60 * 60;

/// Returns whether a put of the key and the value, or the key's removal where there is no value,
/// may be written by a component on the host, or by the operator where there is none, as the
/// declaration states. A value must be postcard of the topic's event, and the key the event's
/// own. A component's key must parse as the event's key, and [`Event::writes`] admit it; the
/// operator writes any key.
type Writes = fn(&Declaration, Option<&Name>, &str, Option<&[u8]>) -> bool;

/// One of locket's own topics: what it keeps, and who may write each key.
struct Own {
    topic: TopicName,
    retention: Retention,
    writes: Writes,
}

impl Own {
    /// Returns `E`'s topic, which keeps `retention`, its keys `E::Key`s.
    fn keyed<E: Event>(retention: Retention) -> Own
    where
        E::Key: FromStr + fmt::Display,
    {
        Own {
            topic: E::TOPIC,
            retention,
            writes: |declaration, host, key, value| {
                let valued =
                    |value| decode::<E>(value).is_ok_and(|event| event.key().to_string() == key);
                value.is_none_or(valued)
                    && host.is_none_or(|host| {
                        (key.parse()).is_ok_and(|key| E::writes(declaration, host, &key))
                    })
            },
        }
    }

    /// Returns `E`'s topic, which keeps `retention`, its one key the empty key.
    fn keyless<E: Event<Key = ()>>(retention: Retention) -> Own {
        Own {
            topic: E::TOPIC,
            retention,
            writes: |declaration, host, key, value| {
                let valued = |value| key.is_empty() && decode::<E>(value).is_ok();
                value.is_none_or(valued)
                    && host.is_none_or(|host| key.is_empty() && E::writes(declaration, host, &()))
            },
        }
    }
}

/// Returns each of locket's own topics.
fn own() -> [Own; 7] {
    [
        Own::keyless::<Signed>(Retention::Forever),
        Own::keyed::<nix::Build>(Retention::Period(PERIOD)),
        Own::keyed::<nix::Switch>(Retention::Period(PERIOD)),
        Own::keyed::<kernel::Status>(Retention::Compact),
        Own::keyless::<kernel::Diagnostic>(Retention::Period(PERIOD)),
        Own::keyed::<certificate::Certificate>(Retention::Period(LIFETIME)),
        Own::keyed::<certificate::Order>(Retention::Period(LIFETIME)),
    ]
}

/// Returns each of locket's own topics, and what it keeps.
pub fn retention() -> [(TopicName, Retention); 7] {
    own().map(|own| (own.topic, own.retention))
}

/// Returns whether `put` may be written by a component on `host`, or by the operator where it
/// is `None`, as `declaration` states: as its topic's [`Own::writes`] admits it where the topic
/// is one of locket's own, and any put of another.
fn writes(declaration: &Declaration, host: Option<&Name>, put: &log::Put) -> bool {
    let mut own = own().into_iter();
    own.find(|own| own.topic == put.topic)
        .is_none_or(|own| (own.writes)(declaration, host, &put.key, put.value.as_deref()))
}

/// Returns `value`'s postcard.
pub fn encode<T: Serialize + ?Sized>(value: &T) -> Vec<u8> {
    postcard::to_allocvec(value).expect("postcard encodes to a vector")
}

/// Returns the value `bytes` are postcard of.
///
/// # Errors
///
/// Returns postcard's error where they are not postcard of a `T`, and
/// [`postcard::Error::DeserializeBadEncoding`] where they hold bytes after it.
pub fn decode<T: DeserializeOwned>(bytes: &[u8]) -> Result<T, postcard::Error> {
    let (value, rest) = postcard::take_from_bytes(bytes)?;
    if !rest.is_empty() {
        return Err(postcard::Error::DeserializeBadEncoding);
    }
    Ok(value)
}

/// Returns the structural hash of `T`: of its fields' names and types, in order.
///
/// A test beside each event and each native request pins its hash, so a change of shape fails a
/// test until the topic's or the interface's major version changes with it.
pub const fn schema_hash<T: Schema + ?Sized>() -> [u8; 8] {
    postcard_schema::key::Key::for_path::<T>("").to_bytes()
}

#[cfg(test)]
mod tests {
    use std::assert_matches;

    use expect_test::expect;

    use super::*;
    use crate::test::{CLOUD, SITE};

    #[test]
    fn a_principal_round_trips_through_its_text() {
        let site = Principal::Component(Placement {
            component: SITE,
            host: CLOUD,
        });
        for principal in [site, Principal::Operator] {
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
    fn an_event_value_with_bytes_after_it_does_not_decode() {
        let status = test::status(&test::declaration(), &CLOUD);
        let bytes = [encode(&status), vec![0]].concat();
        let read = decode::<kernel::Status>(&bytes);
        assert_eq!(read, Err(postcard::Error::DeserializeBadEncoding));
    }

    /// wit-bindgen's types of the interfaces whose types the crate's build takes as its own.
    #[allow(
        missing_docs,
        missing_debug_implementations,
        unsafe_code,
        clippy::all,
        clippy::pedantic,
        reason = "wit-bindgen generates the items and documents what the WIT documents"
    )]
    mod wit {
        wit_bindgen::generate!({
            inline: r#"
                package locket:schema-test;

                world types {
                    import locket:kernel/kernel@2.0.0;
                    import locket:nix/store@2.0.0;
                }
            "#,
            path: [
                "../locket/wit/component.wit",
                "../locket/wit/kernel.wit",
                "../locket/wit/nix.wit",
            ],
            additional_derives: [serde::Serialize],
            generate_all,
        });
    }

    // The build carries `signed` and `store-path` as `Signed` and `StorePath`: each encodes as
    // wit-bindgen's type of the WIT does.
    #[test]
    fn signed_and_a_store_path_encode_as_their_wit() {
        let signed = Signed {
            declaration: vec![1, 2],
            signature: vec![3],
        };
        let wit = wit::locket::kernel::kernel::Signed {
            declaration: vec![1, 2],
            signature: vec![3],
        };
        assert_eq!(postcard::to_allocvec(&signed), postcard::to_allocvec(&wit));
        let path = "/nix/store/0c0xg1fp4f8wg2nfz3dnp5z7jd9ddx0m-hello-2.12.1";
        let wit: wit::locket::nix::store::StorePath = path.to_owned();
        let store_path = nix::StorePath(path.to_owned());
        assert_eq!(
            postcard::to_allocvec(&store_path),
            postcard::to_allocvec(&wit)
        );
    }

    #[test]
    fn schemas() {
        expect![[r#"
            Principal 4fde73f00081cc7d
            Placement 2db939e9575e3023
            Error 85f31568386043f4
        "#]]
        .assert_eq(&schemas!(Principal, Placement, Error));
    }
}
