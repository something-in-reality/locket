//! What locket signs, logs and sends.
//!
//! The [`Declaration`](declaration::Declaration) and the routes it derives; the [`TopicName`]s of the
//! log and what each [`Retention`]s; the [`Principal`] of a request; the [`Event`]s of locket's topics
//! ([`certificate`], [`kernel`], [`log`], [`nix`], [`object`]); the requests native components send
//! each other ([`native`], [`ssh`]); and the values of the providers' interfaces ([`provider`]).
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

use declaration::Signed;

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

/// The interfaces locket names, each as a world names it, with its version.
pub mod interface {
    /// `wasi:http/handler`: a component that imports it is at the edge, and one that exports it
    /// serves names.
    pub const HTTP_HANDLER: &str = "wasi:http/handler@0.3.2";
    /// `locket:keyvalue/store`: a topic as a bucket. Its exporter is the log.
    pub const KEYVALUE_STORE: &str = "locket:keyvalue/store@0.1.0";
    /// `locket:keyvalue/atomics`: a conditional event.
    pub const KEYVALUE_ATOMICS: &str = "locket:keyvalue/atomics@0.1.0";
    /// `locket:keyvalue/batch`: several events of a topic in one request.
    pub const KEYVALUE_BATCH: &str = "locket:keyvalue/batch@0.1.0";
    /// `locket:keyvalue/watcher`: exported by a component told each change of the topics it
    /// watches.
    pub const KEYVALUE_WATCHER: &str = "locket:keyvalue/watcher@0.1.0";
    /// `locket:blobstore/types`: the blobstore interfaces' types.
    pub const BLOBSTORE_TYPES: &str = "locket:blobstore/types@0.1.0";
    /// `locket:blobstore/container`: a container's objects.
    pub const BLOBSTORE_CONTAINER: &str = "locket:blobstore/container@0.1.0";
    /// `locket:blobstore/blobstore`: containers, by name.
    pub const BLOBSTORE: &str = "locket:blobstore/blobstore@0.1.0";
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
    /// `locket:nix/store`: a nix store, read and added in nix's export format.
    pub const NIX_STORE: &str = crate::nix::STORE;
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
    /// Nobody known.
    Anonymous,
}

impl Principal {
    /// Returns the component the principal is, on its host, where it is one.
    pub fn placement(&self) -> Option<&Placement> {
        match self {
            Principal::Component(placement) => Some(placement),
            Principal::Operator | Principal::Anonymous => None,
        }
    }

    /// Returns whether a request from this principal may act as `author`: a component's for
    /// any component of its own host, the operator's for the operator.
    pub fn vouches(&self, author: &Principal) -> bool {
        match (self, author) {
            (Principal::Component(from), Principal::Component(author)) => from.host == author.host,
            (Principal::Operator, Principal::Operator) => true,
            _ => false,
        }
    }
}

impl fmt::Display for Principal {
    /// Writes the principal: `component:log@exeter`, `operator`, `anonymous`.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Principal::Component(placement) => {
                write!(f, "component:{}@{}", placement.component, placement.host)
            }
            Principal::Operator => f.write_str("operator"),
            Principal::Anonymous => f.write_str("anonymous"),
        }
    }
}

impl FromStr for Principal {
    type Err = identity::Error;

    /// Parses the principal as [`Display`](fmt::Display) writes it.
    ///
    /// # Errors
    ///
    /// Returns [`identity::Error::Value`] for text that is no principal.
    fn from_str(s: &str) -> Result<Principal, identity::Error> {
        let invalid = || identity::Error::Value {
            expected: "a principal: `component:<component>@<host>`, `operator` or `anonymous`",
            found: s.to_owned(),
            source: None,
        };
        Ok(match s.split_once(':') {
            None if s == "operator" => Principal::Operator,
            None if s == "anonymous" => Principal::Anonymous,
            Some(("component", placement)) => {
                let (component, host) = placement.split_once('@').ok_or_else(invalid)?;
                Principal::Component(Placement {
                    component: component.parse()?,
                    host: host.parse()?,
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
    /// The key the component's host derives for it, as 64 hexadecimal digits: set where the
    /// component is granted `key`.
    pub const KEY: &str = "key";
    /// The DNS name the locket's relay is served at: set on a host of a locket that states one.
    pub const RELAY: &str = "relay";

    /// Returns whether `name` is a setting the kernel gives, which no file states.
    pub fn is_kernels(name: &str) -> bool {
        matches!(name, HOST | LOCKET | LOCKET_ID | KEY | RELAY)
    }

    /// The directory of the images of the `locket` command's release, each `<platform>.raw.zst`:
    /// set where a component's `filesystem` grant names it.
    pub const IMAGES: &str = "images";

    /// The directory of the guests the machine running the `locket` command runs, each
    /// `<host>/`: set where a component's `filesystem` grant names it.
    pub const GUESTS: &str = "guests";

    /// Returns whether `name` is a setting the `locket` command gives, which no file states.
    pub fn is_commands(name: &str) -> bool {
        matches!(name, IMAGES | GUESTS)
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
    #[error("retry: {0}")]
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

    /// Returns the error a request answers for `error`: its [`Report`], as [`Error::Retry`] where
    /// `transient`, and as [`Error::Reject`] otherwise.
    pub fn of(error: &(dyn std::error::Error + 'static), transient: bool) -> Error {
        let report = Report::new(error).to_string();
        if transient {
            Error::Retry(report)
        } else {
            Error::Reject(report)
        }
    }
}

impl From<postcard::Error> for Error {
    /// Returns a value that does not decode as a refusal.
    fn from(error: postcard::Error) -> Error {
        Error::of(&error, false)
    }
}

impl From<identity::Error> for Error {
    /// Returns a value `identity` refuses, a name or an id that does not parse, as a refusal.
    fn from(error: identity::Error) -> Error {
        Error::Reject(error.to_string())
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
}

/// The period a topic that keeps a period keeps its events for, in seconds: thirty days.
const PERIOD: u64 = 30 * 24 * 60 * 60;

/// Returns each of locket's own topics, and what it keeps.
pub fn retention() -> [(TopicName, Retention); 6] {
    [
        (Signed::TOPIC, Retention::Forever),
        (nix::Build::TOPIC, Retention::Period(PERIOD)),
        (nix::Switch::TOPIC, Retention::Period(PERIOD)),
        (kernel::Status::TOPIC, Retention::Compact),
        (kernel::Diagnostic::TOPIC, Retention::Period(PERIOD)),
        (certificate::Certificate::TOPIC, Retention::Compact),
    ]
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
    use crate::test::{CLOUD, GUEST, SITE};

    #[test]
    fn a_component_vouches_only_for_its_own_host() {
        let on = |component: Name, host: Name| Principal::Component(Placement { component, host });
        let site = on(SITE, CLOUD);
        for (from, author, vouched) in [
            (&site, on(SITE, CLOUD), true),
            (&site, on(Name::from_static(native::LOG), CLOUD), true),
            (&site, on(SITE, GUEST), false),
            (&site, Principal::Operator, false),
            (&site, Principal::Anonymous, false),
            (&Principal::Operator, Principal::Operator, true),
            (&Principal::Operator, site.clone(), false),
            (&Principal::Anonymous, Principal::Anonymous, false),
        ] {
            assert_eq!(from.vouches(&author), vouched, "{from} as {author}");
        }
    }

    #[test]
    fn a_principal_round_trips_through_its_text() {
        let site = Principal::Component(Placement {
            component: SITE,
            host: CLOUD,
        });
        for principal in [site, Principal::Operator, Principal::Anonymous] {
            let read = principal.to_string().parse::<Principal>();
            assert_eq!(read.expect("a principal's text"), principal);
        }
        for refused in ["component:x", "Operator"] {
            assert_matches!(
                refused.parse::<Principal>(),
                Err(identity::Error::Value { .. })
            );
        }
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
                    import locket:kernel/kernel@1.0.0;
                    import locket:nix/store@1.0.0;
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
            Principal b7c09e287fe182e0
            Placement 2db939e9575e3023
            Error 85f31568386043f4
        "#]]
        .assert_eq(&schemas!(Principal, Placement, Error));
    }
}
