//! The contract every locket component is written against.
//!
//! A component is its world: the interfaces it imports and exports, typed WIT in WASI 0.3's
//! idiom. Locket's own packages are under `wit/`: `locket:component` (the `error` every request
//! may answer), `locket:proc`, the providers' `locket:machine`, `locket:dns` and `locket:bucket`,
//! `locket:deploy`, and the interfaces of state, `locket:keyvalue`, `locket:messaging` and
//! `locket:blobstore`, which `log` and `blob` serve.
//!
//! This crate holds what components and kernels share beside the WIT: the
//! [`Declaration`](declaration::Declaration) and the routes it derives, the [`Name`]s of lockets,
//! hosts and components, the [`Topic`]s of the log and what each [`Keep`]s, the [`Principal`] of a
//! request, the [`Event`]s of locket's topics, the requests native components send each other
//! ([`native`]), the values of the providers' interfaces ([`provider`]) and of `deploy`'s
//! ([`deploy`]), and, in a component,
//! typed topics over `locket:keyvalue` and `locket:messaging` ([`guest`]).
//!
//! An error is written with its sources on one line by [`Report`], and a wait after failures in
//! a row is [`backoff`]'s.

use std::fmt;
use std::str::FromStr;
use std::time::Duration;

pub use postcard_schema::Schema;
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};

pub use blob::Hash;
pub use name::Name;
pub use report::Report;
pub use topic::{Keep, Topic};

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

pub mod blob;
pub mod certificate;
pub mod declaration;
pub mod deploy;
pub mod guest;
pub mod kernel;
pub mod log;
pub mod mail;
mod name;
pub mod native;
pub mod nix;
pub mod provider;
mod report;
pub mod ssh;
mod topic;

/// The interfaces the contract names, each as a world names it, with its version.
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
    /// `locket:messaging/types`: the messaging interfaces' types.
    pub const MESSAGING_TYPES: &str = "locket:messaging/types@0.1.0";
    /// `locket:messaging/producer`: publishes an event with no key.
    pub const MESSAGING_PRODUCER: &str = "locket:messaging/producer@0.1.0";
    /// `locket:messaging/incoming-handler`: exported by a component handed each event of the
    /// topics it consumes, once.
    pub const MESSAGING_INCOMING_HANDLER: &str = "locket:messaging/incoming-handler@0.1.0";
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
    /// `locket:deploy/deploy`: evaluates the locket's files.
    pub const DEPLOY: &str = "locket:deploy/deploy@1.0.0";
    /// `locket:secrets/opener`: exported by the component that places its host's secrets, which
    /// are its settings.
    pub const OPENER: &str = "locket:secrets/opener@1.0.0";
    /// `locket:log/log`: `log`'s own requests between hosts.
    pub const LOG: &str = "locket:log/log@1.0.0";
}

/// Who makes a request, as the kernel that delivers it has verified.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize, Schema)]
pub enum Principal {
    /// A component, on the host named.
    Component(Placement),
    /// A person, by the address a token proves.
    Person(String),
    /// Nobody known.
    Anonymous,
}

impl Principal {
    /// Returns the address of the person the principal is, where it is one.
    pub fn person(&self) -> Option<&str> {
        match self {
            Principal::Person(address) => Some(address),
            Principal::Component(_) | Principal::Anonymous => None,
        }
    }

    /// Returns the component the principal is, on its host, where it is one.
    pub fn placement(&self) -> Option<&Placement> {
        match self {
            Principal::Component(placement) => Some(placement),
            Principal::Person(_) | Principal::Anonymous => None,
        }
    }
}

impl fmt::Display for Principal {
    /// Writes the principal as the header [`PRINCIPAL`] carries it: `component:log@exeter`,
    /// `person:alice@example.org`, `anonymous`.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Principal::Component(placement) => {
                write!(f, "component:{}@{}", placement.component, placement.host)
            }
            Principal::Person(address) => write!(f, "person:{address}"),
            Principal::Anonymous => f.write_str("anonymous"),
        }
    }
}

impl FromStr for Principal {
    type Err = Error;

    /// Parses the principal as [`Display`](fmt::Display) writes it.
    fn from_str(s: &str) -> Result<Principal> {
        let invalid = || Error::Reject(format!("invalid principal `{s}`"));
        Ok(match s.split_once(':') {
            None if s == "anonymous" => Principal::Anonymous,
            Some(("person", address)) => Principal::Person(address.into()),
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

/// The header of a `wasi:http` request that names its principal. The kernel sets it on every
/// request it delivers, and removes any the request arrived with.
pub const PRINCIPAL: &str = "locket-principal";

/// The cookie a browser carries a person's token in. `authentication` sets it, and
/// `reverse-proxy` sends it on as the request's `authorization: Bearer` header.
pub const SESSION: &str = "locket-session";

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

    /// Returns whether `name` is a setting the kernel gives, which no file states.
    pub fn is_kernels(name: &str) -> bool {
        matches!(name, HOST | LOCKET | LOCKET_ID | KEY)
    }

    /// The locket's directory on the host the `locket` command runs on: set where a component's
    /// `filesystem` grant names it.
    pub const DIRECTORY: &str = "directory";
    /// The directory of the images of the `locket` command's release, each `<platform>.raw.zst`:
    /// set where a component's `filesystem` grant names it.
    pub const IMAGES: &str = "images";

    /// Returns whether `name` is a setting the `locket` command gives, which no file states.
    pub fn is_commands(name: &str) -> bool {
        matches!(name, DIRECTORY | IMAGES)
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

/// A response, or why there is none.
pub type Result<T, E = Error> = std::result::Result<T, E>;

/// An event of one of locket's topics, and the type of its key.
///
/// An event's value in the log is its postcard. A topic's name carries its major version, so an
/// event of a changed shape is published on a new topic; a test beside each event pins its
/// [`schema_hash`].
pub trait Event: Serialize + DeserializeOwned + Schema {
    /// The topic, by name and major version: `locket:run@1`.
    const TOPIC: Topic;

    /// The key the topic holds its newest event by: a type written and parsed as a string,
    /// through `Display` and `FromStr`, or `()` where the topic's events have no key.
    type Key;

    /// Returns the event's key.
    fn key(&self) -> Self::Key;
}

/// The period a topic that keeps a period keeps its events for, in seconds: thirty days.
const PERIOD: u64 = 30 * 24 * 60 * 60;

/// Returns each of locket's own topics, and what it keeps.
pub fn keep() -> [(Topic, Keep); 13] {
    [
        (Signed::TOPIC, Keep::Every),
        (nix::Derivation::TOPIC, Keep::Period(PERIOD)),
        (nix::Run::TOPIC, Keep::Period(PERIOD)),
        (blob::COMPONENT, Keep::Newest),
        (nix::NAR, Keep::Newest),
        (nix::Narinfo::TOPIC, Keep::Newest),
        (nix::Switch::TOPIC, Keep::Period(PERIOD)),
        (kernel::Status::TOPIC, Keep::Newest),
        (kernel::Diagnostic::TOPIC, Keep::Period(PERIOD)),
        (certificate::Certificate::TOPIC, Keep::Newest),
        (mail::Message::TOPIC, Keep::Period(PERIOD)),
        (log::Position::TOPIC, Keep::Newest),
        (log::DeadLetter::TOPIC, Keep::Period(PERIOD)),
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
/// Returns [`Error::Reject`] where they are not postcard of a `T`, or hold bytes after it.
pub fn decode<T: DeserializeOwned>(bytes: &[u8]) -> Result<T> {
    let (value, rest) = postcard::take_from_bytes(bytes)
        .map_err(|error| Error::Reject(format!("undecodable: {error}")))?;
    if !rest.is_empty() {
        return Err(Error::Reject(format!(
            "undecodable: {} bytes after the value",
            rest.len()
        )));
    }
    Ok(value)
}

/// Returns the wait after the `failures`th failure in a row: `first`, doubled with each failure
/// after the first, up to `longest`.
///
/// # Examples
///
/// ```
/// use std::time::Duration;
///
/// let (first, longest) = (Duration::from_secs(1), Duration::from_secs(60));
/// let waits = [1, 2, 3, 7, 8].map(|failures| locket::backoff(first, longest, failures).as_secs());
/// assert_eq!(waits, [1, 2, 4, 60, 60]);
/// ```
pub fn backoff(first: Duration, longest: Duration, failures: u32) -> Duration {
    let doublings = failures.saturating_sub(1).min(31);
    first.saturating_mul(1 << doublings).min(longest)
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
    use std::collections::BTreeSet;

    use expect_test::expect;

    use super::*;

    #[test]
    fn a_principal_is_written_and_parsed() {
        let principals = [
            Principal::Component(Placement {
                component: Name::from_static("log"),
                host: Name::from_static("exeter"),
            }),
            Principal::Person("alice@example.org".into()),
            Principal::Anonymous,
        ];
        for principal in principals {
            assert_eq!(principal.to_string().parse::<Principal>(), Ok(principal));
        }
        assert_eq!(
            Principal::Component(Placement {
                component: Name::from_static("log"),
                host: Name::from_static("exeter"),
            })
            .to_string(),
            "component:log@exeter"
        );
        for invalid in ["operator", "host:exeter", "component:log"] {
            assert!(invalid.parse::<Principal>().is_err(), "{invalid}");
        }
    }

    #[test]
    fn decoding_refuses_bytes_after_the_value() {
        assert_eq!(decode::<u8>(&encode(&7u8)), Ok(7));
        assert!(decode::<u8>(&encode(&(7u8, 8u8))).is_err());
    }

    #[test]
    fn each_of_locket_s_topics_is_kept_once() {
        let topics: BTreeSet<Topic> = keep().into_iter().map(|(topic, _)| topic).collect();
        assert_eq!(topics.len(), keep().len());
    }

    #[test]
    fn schemas() {
        expect![[r#"
            Principal 25a80edab43b88ae
            Placement 2db939e9575e3023
            Error 85f31568386043f4
        "#]]
        .assert_eq(&schemas!(Principal, Placement, Error));
    }
}
