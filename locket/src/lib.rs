//! The contract every locket component is written against.
//!
//! A component is its world: a WIT file that names what it imports and what it exports. Outside
//! WASI, a line of a world names a package and one of five interfaces:
//!
//! | Line | Means |
//! |---|---|
//! | `export <c>/handler` | Handles the requests of `<c>` |
//! | `import <c>/client` | Sends requests to the component that exports `<c>/handler` |
//! | `import <t>/producer` | Publishes the topic `<t>` |
//! | `import <t>/reader` | Reads and watches the topic |
//! | `import <t>/consumer` | Takes each event of the topic, once across its replicas |
//!
//! Every import has one shape, `send`, and every export the other, `handle`: bytes in and bytes
//! out, with the [`Principal`] the kernel verified. The bytes are postcard of a Rust type both
//! ends share. A [`Request`] names the package whose handler takes it, and an [`Event`] its
//! topic; the three imports of a topic are requests of [`log`].
//!
//! [`component!`] reads `world.wit` beside the crate's `Cargo.toml`, routes each export and each
//! consumed topic to a function, and gives the crate a [`Client`] of its imports:
//!
//! ```ignore
//! // world.wit
//! // world prover {
//! //     export verify:prover/handler@1.0.0;
//! //     import verify:proofs/producer@1.0.0;
//! //     import locket:blob/client@1.0.0;
//! // }
//! locket::component! {
//!     "verify:prover/handler" => prove,
//! }
//!
//! async fn prove(principal: Principal, request: Prove) -> locket::Result<Proved> {
//!     let proof = blob::add(&WORLD, "application/octet-stream", &bytes).await?;
//!     WORLD.publish(&Proof { workload: request.workload, proof }).await?;
//!     Ok(Proved { .. })
//! }
//! ```
//!
//! `WORLD` sends only on the imports the world names: a request of a package, or an event of a
//! topic, that the world does not import fails the build.
//!
//! This crate also defines the requests, responses and events of locket's own packages, one
//! module each.

use std::fmt;
use std::future::Future;
use std::str::FromStr;

pub use macros::component;
pub use postcard_schema::Schema;
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
pub use world::Interface;

pub use runtime::{config, proc};

mod runtime;

#[doc(hidden)]
pub mod __private {
    #[cfg(target_arch = "wasm32")]
    pub use wasip3;
    pub use wit_bindgen;

    pub use crate::__generate as generate;
    pub use crate::runtime::{consumed, consumer, handle, handled, run, types, unimported};
}

pub mod blob;
pub mod bucket;
pub mod certificate;
pub mod declaration;
pub mod deploy;
pub mod dns;
pub mod kernel;
pub mod log;
pub mod machine;
pub mod mail;
pub mod nix;
pub mod pin;
pub mod provider;

/// The WIT of `locket:plug@1.0.0`: [`Principal`], [`Error`] and the two shapes.
pub const PLUG_WIT: &str = include_str!("../wit/plug.wit");

/// The WIT of a named package's five interfaces, with `{package}` for its name and version.
pub const PACKAGE_WIT: &str = include_str!("../wit/package.wit");

/// The WIT of `locket:proc@1.0.0`.
pub const PROC_WIT: &str = include_str!("../wit/proc.wit");

/// Who makes a request, as the kernel that delivers it has verified.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize, Schema)]
pub enum Principal {
    /// A component, on the host named.
    Component(Placement),
    /// A host's kernel.
    Host(String),
    /// A `locket` process the locket's key admits.
    Operator,
    /// A person, by the address a token proves.
    Person(String),
    /// Nobody known.
    Anonymous,
}

impl fmt::Display for Principal {
    /// Writes the principal as the header [`PRINCIPAL`] carries it: `component:log@exeter`,
    /// `host:exeter`, `operator`, `person:alice@example.org`, `anonymous`.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Principal::Component(placement) => {
                write!(f, "component:{}@{}", placement.component, placement.host)
            }
            Principal::Host(host) => write!(f, "host:{host}"),
            Principal::Operator => f.write_str("operator"),
            Principal::Person(address) => write!(f, "person:{address}"),
            Principal::Anonymous => f.write_str("anonymous"),
        }
    }
}

impl FromStr for Principal {
    type Err = Error;

    fn from_str(s: &str) -> Result<Principal> {
        let invalid = || Error::Reject(format!("invalid principal `{s}`"));
        Ok(match s.split_once(':') {
            None if s == "operator" => Principal::Operator,
            None if s == "anonymous" => Principal::Anonymous,
            Some(("host", host)) => Principal::Host(host.into()),
            Some(("person", address)) => Principal::Person(address.into()),
            Some(("component", placement)) => {
                let (component, host) = placement.split_once('@').ok_or_else(invalid)?;
                Principal::Component(Placement { component: component.into(), host: host.into() })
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
    /// The key the component's host derives for it, as 64 hexadecimal digits: set where the
    /// component is granted `key`.
    pub const KEY: &str = "key";
}

/// A component on one of its hosts.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize, Schema)]
pub struct Placement {
    /// The component's name in the declaration.
    pub component: String,
    /// The host's name in the declaration.
    pub host: String,
}

/// Why a request has no response.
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

/// A request of a package, and the type of its response.
///
/// A package has one request type. Where it handles several operations the type is an enum, and
/// so is its response.
pub trait Request: Serialize + DeserializeOwned + Schema {
    /// The package whose handler takes it, by name and major version: `locket:blob@1`.
    const PACKAGE: &'static str;
    /// What its handler returns.
    type Response: Serialize + DeserializeOwned + Schema;
}

/// An event of a topic, and the type of its key.
pub trait Event: Serialize + DeserializeOwned + Schema {
    /// The topic, by its package's name and major version: `locket:run@1`.
    const TOPIC: &'static str;
    /// The key the topic holds its newest event by. `()` where the topic holds one.
    type Key: Serialize + DeserializeOwned + Schema;

    /// Returns the event's key.
    fn key(&self) -> Self::Key;

    /// Returns the blobs the event names, which the log keeps while the event is its key's
    /// newest.
    fn blobs(&self) -> Vec<Blob> {
        Vec::new()
    }
}

/// An event as the log holds it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Record<E: Event> {
    /// Its position in the log's one sequence.
    pub offset: u64,
    /// When the log stored it, in nanoseconds since the Unix epoch.
    pub time: u64,
    /// Who published it.
    pub author: Principal,
    /// Its key.
    pub key: E::Key,
    /// The event; `None` where it removes its key.
    pub value: Option<E>,
}

/// The BLAKE3 hash of a blob's content.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize, Schema)]
pub struct Hash(pub [u8; 32]);

impl fmt::Display for Hash {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.0.iter().try_for_each(|byte| write!(f, "{byte:02x}"))
    }
}

impl fmt::Debug for Hash {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "Hash({self})")
    }
}

impl FromStr for Hash {
    type Err = Error;

    /// Parses 64 hexadecimal digits.
    fn from_str(s: &str) -> Result<Hash> {
        let invalid = || Error::Reject(format!("invalid hash `{s}`"));
        if s.len() != 64 || !s.is_ascii() {
            return Err(invalid());
        }
        let mut hash = [0; 32];
        for (byte, digits) in hash.iter_mut().zip(s.as_bytes().chunks(2)) {
            let digits = std::str::from_utf8(digits).map_err(|_| invalid())?;
            *byte = u8::from_str_radix(digits, 16).map_err(|_| invalid())?;
        }
        Ok(Hash(hash))
    }
}

/// A blob: content named by its hash, with its size and media type.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize, Schema)]
pub struct Blob {
    /// The BLAKE3 hash of the content.
    pub hash: Hash,
    /// The content's length in bytes.
    pub size: u64,
    /// The content's media type (RFC 6838): `application/wasm`.
    pub media_type: String,
}

/// The imports of a world, typed.
///
/// A component's `WORLD` implements it over the component's imports, and a kernel implements it
/// for the principal it is. Only [`send_bytes`](Client::send_bytes) is required.
///
/// A provided method sends on one import: [`send`](Client::send) on the `client` of the request's
/// package; [`publish`](Client::publish), [`publish_if`](Client::publish_if) and
/// [`remove`](Client::remove) on the `producer` of the event's topic; [`get`](Client::get),
/// [`list`](Client::list), [`range`](Client::range) and [`watch`](Client::watch) on its `reader`;
/// [`poll`](Client::poll) and [`commit`](Client::commit) on its `consumer`. Where
/// [`IMPORTS`](Client::IMPORTS) does not list that import, the method fails to build: its
/// assertion is evaluated as the method is compiled for the type, so `cargo build` reports it and
/// `cargo check` does not.
#[allow(async_fn_in_trait, reason = "a component's futures stay on its one thread")]
pub trait Client {
    /// The imports the client sends on, each a package by name and major version and one of its
    /// interfaces; `None` where it sends on any, as a kernel does.
    const IMPORTS: Option<&'static [(&'static str, Interface)]> = None;

    /// Sends `request` on the import `interface` of `package`, and returns the response's bytes.
    ///
    /// `package` is named with its major version, as [`Request::PACKAGE`] and [`Event::TOPIC`]
    /// are.
    fn send_bytes(
        &self,
        package: &str,
        interface: Interface,
        request: Vec<u8>,
    ) -> impl Future<Output = Result<Vec<u8>>>;

    /// Sends `request` to the component that handles its package.
    async fn send<R: Request>(&self, request: &R) -> Result<R::Response> {
        const {
            assert!(
                imports(Self::IMPORTS, R::PACKAGE, Interface::Client),
                "the world does not import the `client` of the request's package"
            )
        };
        decode(&self.send_bytes(R::PACKAGE, Interface::Client, encode(request)).await?)
    }

    /// Publishes `event` on its topic, and returns its offset.
    async fn publish<E: Event>(&self, event: &E) -> Result<u64> {
        match self.publish_if(event, log::Expected::Any).await? {
            Ok(offset) => Ok(offset),
            Err(conflict) => Err(Error::Reject(format!("unconditional publish refused: {conflict:?}"))),
        }
    }

    /// Publishes `event` if its key's newest event is as `expected`.
    ///
    /// Returns the event's offset, or the [`Conflict`](log::Conflict) that refused it.
    async fn publish_if<E: Event>(
        &self,
        event: &E,
        expected: log::Expected,
    ) -> Result<Result<u64, log::Conflict>> {
        const {
            assert!(
                imports(Self::IMPORTS, E::TOPIC, Interface::Producer),
                "the world does not import the `producer` of the event's topic"
            )
        };
        let request = log::Request::Append {
            topic: E::TOPIC.into(),
            key: encode(&event.key()),
            value: Some(encode(event)),
            blobs: event.blobs(),
            expected,
        };
        log::appended(self.log(E::TOPIC, Interface::Producer, &request).await?)
    }

    /// Removes `key` from `E`'s topic: publishes an event with no value, and returns its offset.
    async fn remove<E: Event>(&self, key: &E::Key) -> Result<u64> {
        const {
            assert!(
                imports(Self::IMPORTS, E::TOPIC, Interface::Producer),
                "the world does not import the `producer` of the event's topic"
            )
        };
        let request = log::Request::Append {
            topic: E::TOPIC.into(),
            key: encode(key),
            value: None,
            blobs: Vec::new(),
            expected: log::Expected::Any,
        };
        log::appended(self.log(E::TOPIC, Interface::Producer, &request).await?)?
            .map_err(|conflict| Error::Reject(format!("unconditional publish refused: {conflict:?}")))
    }

    /// Returns the newest event of `key`, or `None` where the key holds none.
    async fn get<E: Event>(&self, key: &E::Key) -> Result<Option<Record<E>>> {
        const {
            assert!(
                imports(Self::IMPORTS, E::TOPIC, Interface::Reader),
                "the world does not import the `reader` of the event's topic"
            )
        };
        let request = log::Request::Get { topic: E::TOPIC.into(), key: encode(key) };
        match self.log(E::TOPIC, Interface::Reader, &request).await? {
            log::Response::Record(record) => record.map(log::Record::decode).transpose(),
            other => Err(log::unexpected(&other)),
        }
    }

    /// Returns the newest event of each key that holds one, in the order of the keys' encodings:
    /// at most `limit`, after the key `after`.
    async fn list<E: Event>(&self, after: Option<&E::Key>, limit: u32) -> Result<Vec<Record<E>>> {
        const {
            assert!(
                imports(Self::IMPORTS, E::TOPIC, Interface::Reader),
                "the world does not import the `reader` of the event's topic"
            )
        };
        let request =
            log::Request::List { topic: E::TOPIC.into(), after: after.map(encode), limit };
        log::records(self.log(E::TOPIC, Interface::Reader, &request).await?)
    }

    /// Returns the topic's events in the order of their offsets: at most `limit`, after the
    /// offset `after`. Returns none where the topic holds no later event.
    async fn range<E: Event>(&self, after: Option<u64>, limit: u32) -> Result<Vec<Record<E>>> {
        const {
            assert!(
                imports(Self::IMPORTS, E::TOPIC, Interface::Reader),
                "the world does not import the `reader` of the event's topic"
            )
        };
        let request =
            log::Request::Range { topic: E::TOPIC.into(), after, limit, wait: false };
        log::records(self.log(E::TOPIC, Interface::Reader, &request).await?)
    }

    /// Returns the topic's events after the offset `after` as [`range`](Client::range) does,
    /// waiting for the next where the topic holds no later event.
    async fn watch<E: Event>(&self, after: Option<u64>, limit: u32) -> Result<Vec<Record<E>>> {
        const {
            assert!(
                imports(Self::IMPORTS, E::TOPIC, Interface::Reader),
                "the world does not import the `reader` of the event's topic"
            )
        };
        let request = log::Request::Range { topic: E::TOPIC.into(), after, limit, wait: true };
        log::records(self.log(E::TOPIC, Interface::Reader, &request).await?)
    }

    /// Takes the next events of `E`'s topic for the sender's consumer group, at most `limit`,
    /// waiting for one.
    ///
    /// [`component!`] calls it for each topic a world consumes, and hands each event to the
    /// function the topic is routed to.
    async fn poll<E: Event>(&self, limit: u32) -> Result<Vec<Record<E>>> {
        const {
            assert!(
                imports(Self::IMPORTS, E::TOPIC, Interface::Consumer),
                "the world does not import the `consumer` of the event's topic"
            )
        };
        let request = log::Request::Poll { topic: E::TOPIC.into(), limit };
        log::records(self.log(E::TOPIC, Interface::Consumer, &request).await?)
    }

    /// Commits the event at `offset` for the sender's consumer group with the `result` of
    /// handling it.
    async fn commit<E: Event>(&self, offset: u64, result: Result<()>) -> Result<()> {
        const {
            assert!(
                imports(Self::IMPORTS, E::TOPIC, Interface::Consumer),
                "the world does not import the `consumer` of the event's topic"
            )
        };
        let request = log::Request::Commit { topic: E::TOPIC.into(), offset, result };
        match self.log(E::TOPIC, Interface::Consumer, &request).await? {
            log::Response::Committed => Ok(()),
            other => Err(log::unexpected(&other)),
        }
    }

    /// Sends `request` to `log` on the import `interface` of `topic`.
    #[doc(hidden)]
    async fn log(
        &self,
        topic: &str,
        interface: Interface,
        request: &log::Request,
    ) -> Result<log::Response> {
        decode(&self.send_bytes(topic, interface, encode(request)).await?)
    }
}

/// Returns whether `imports` lists the import `interface` of `package`, or is `None`.
const fn imports(
    imports: Option<&[(&str, Interface)]>,
    package: &str,
    interface: Interface,
) -> bool {
    let Some(imports) = imports else {
        return true;
    };
    let mut i = 0;
    while i < imports.len() {
        let (name, of) = imports[i];
        if of as u8 == interface as u8 && runtime::str_eq(name, package) {
            return true;
        }
        i += 1;
    }
    false
}

/// Returns `value`'s postcard.
pub fn encode<T: Serialize + ?Sized>(value: &T) -> Vec<u8> {
    postcard::to_allocvec(value).expect("postcard encodes to a vector")
}

/// Returns the value `bytes` are postcard of.
///
/// # Errors
///
/// Returns [`Error::Reject`] where they are postcard of another type.
pub fn decode<T: DeserializeOwned>(bytes: &[u8]) -> Result<T> {
    postcard::from_bytes(bytes).map_err(|error| Error::Reject(format!("undecodable: {error}")))
}

/// Returns the structural hash of `T`: of its fields' names and types, in order.
///
/// A test beside each request, response and event pins its hash, so a change of shape fails a
/// test until the package's major version changes with it.
pub const fn schema_hash<T: Schema + ?Sized>() -> [u8; 8] {
    postcard_schema::key::Key::for_path::<T>("").to_bytes()
}
