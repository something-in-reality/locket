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
//! | `import <t>/consumer` | Takes each event of the topic once |
//!
//! Every import has one shape, `send`, and every export the other, `handle`: bytes in and bytes
//! out, with the [`Principal`] the kernel verified and the [`Import`] the request was sent on.
//! The bytes are postcard of a Rust type both ends share. Each operation is a [`Request`] with one
//! response type, and a package's [`Package`] holds its operations. An [`Event`] names its topic;
//! the three imports of a topic are routed to `log`, whose operations are in [`log`].
//!
//! Beside them, a world imports `locket:blob/store` ([`blob`]) and `locket:proc/proc`
//! ([`proc`]), which the kernel serves natively.
//!
//! [`component!`] reads `world.wit` beside the crate's `Cargo.toml`, routes each export and each
//! consumed topic to a function, and gives the crate a [`Client`] of its imports, `WORLD`.
//!
//! This crate also defines the operations and events of locket's own packages, one module each.

use std::fmt;
use std::future::Future;
use std::str::FromStr;

pub use macros::component;
pub use postcard_schema::Schema;
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
pub use world::Interface;

pub use blob::{Blob, Hash};
pub use runtime::{config, proc};

/// Returns each type's name and [`schema_hash`], one line each, for a test to pin.
#[cfg(test)]
macro_rules! schemas {
    ($($ty:ty),* $(,)?) => {{
        let mut schemas = String::new();
        $(
            let hash: String =
                $crate::schema_hash::<$ty>().iter().map(|byte| format!("{byte:02x}")).collect();
            schemas.push_str(&format!("{} {hash}\n", stringify!($ty)));
        )*
        schemas
    }};
}

mod runtime;

#[doc(hidden)]
pub mod __private {
    #[cfg(target_arch = "wasm32")]
    pub use wasip3;
    pub use wit_bindgen;

    pub use crate::__generate as generate;
    pub use crate::runtime::{
        Handler, consumed, consumer, handle, handled, run, types, unimported,
    };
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
pub mod native;
pub mod nix;
pub mod provider;
pub mod ssh;

/// The WIT of `locket:plug@1.0.0`: [`Principal`], [`Import`], [`Error`] and the two shapes.
pub const PLUG_WIT: &str = include_str!("../wit/plug.wit");

/// The WIT of a named package's five interfaces, with `{package}` for its name and version.
pub const PACKAGE_WIT: &str = include_str!("../wit/package.wit");

/// The WIT of `locket:proc@1.0.0`.
pub const PROC_WIT: &str = include_str!("../wit/proc.wit");

/// The WIT of `locket:blob@1.0.0`.
pub const BLOB_WIT: &str = include_str!("../wit/blob.wit");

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

/// The import a request was sent on, which the kernel admitted: a package and one of the four
/// interfaces a world imports. Its interface is never [`Interface::Handler`].
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize, Schema)]
pub struct Import {
    /// The package, or the topic, by name and major version: `locket:run@1`.
    pub package: String,
    /// The interface.
    pub interface: Interface,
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

/// A package's wire type: what each of its requests is sent as, and what its handler takes.
///
/// A package with one operation is its own wire type. One with several has an enum of them,
/// which derives `derive_more::From`.
pub trait Package: Serialize + DeserializeOwned + Schema {
    /// The package, by name and major version: `locket:deploy@1`.
    const NAME: &'static str;
}

/// One operation of a package, and the type of its response.
///
/// A client sends it with [`Client::send`] and gets `Response`. Its handler answers it with
/// [`respond`].
///
/// # Examples
///
/// ```
/// use locket::{Package, Request, Schema};
/// use serde::{Deserialize, Serialize};
///
/// #[derive(Serialize, Deserialize, Schema, derive_more::From)]
/// enum Prover {
///     Prove(Prove),
///     Verify(Verify),
/// }
///
/// impl Package for Prover {
///     const NAME: &'static str = "verify:prover@1";
/// }
///
/// #[derive(Serialize, Deserialize, Schema)]
/// struct Prove(Vec<u8>);
///
/// impl Request for Prove {
///     type Response = Vec<u8>;
///     type Package = Prover;
/// }
///
/// #[derive(Serialize, Deserialize, Schema)]
/// struct Verify(Vec<u8>);
///
/// impl Request for Verify {
///     type Response = bool;
///     type Package = Prover;
/// }
///
/// assert_eq!(Verify::PACKAGE, "verify:prover@1");
/// ```
pub trait Request: Serialize + DeserializeOwned + Schema {
    /// What the handler answers.
    type Response: Serialize + DeserializeOwned + Schema;
    /// The package's wire type, which holds each of its operations.
    type Package: Package + From<Self>;
    /// The package whose handler takes the request, by name and major version.
    const PACKAGE: &'static str = <Self::Package as Package>::NAME;
}

/// Returns the encoding of `response`, the response of an operation `R`: what a handler answers
/// a request of `R` with.
///
/// The type of `response` is checked against `R`'s, so a handler answers each operation with
/// that operation's response.
pub fn respond<R: Request>(response: &R::Response) -> Vec<u8> {
    encode(response)
}

/// An event of a topic, and the type of its key.
pub trait Event: Serialize + DeserializeOwned + Schema {
    /// The topic, by its package's name and major version: `locket:run@1`.
    const TOPIC: &'static str;
    /// The key the topic holds its newest event by. `()` where the topic holds one.
    type Key: Serialize + DeserializeOwned + Schema;

    /// Returns the event's key.
    fn key(&self) -> Self::Key;

    /// Returns the blobs the event names, which the store hosts keep while the event is its
    /// key's newest.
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

/// The imports of a world, typed.
///
/// A component's `WORLD` implements it over the component's imports, and a kernel implements it
/// for each native component. Only [`send_bytes`](Client::send_bytes) is required.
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

    /// Sends `request` to the component that handles its package, and returns its response.
    async fn send<R: Request>(&self, request: R) -> Result<R::Response> {
        const {
            assert!(
                imports(Self::IMPORTS, R::PACKAGE, Interface::Client),
                "the world does not import the `client` of the request's package"
            )
        };
        exchange(self, R::PACKAGE, Interface::Client, request).await
    }

    /// Publishes `event` on its topic, and returns its offset.
    async fn publish<E: Event>(&self, event: &E) -> Result<u64> {
        self.publish_if(event, log::Expected::Any).await?.map_err(refused)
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
        let append = log::Append {
            key: encode(&event.key()),
            value: Some(encode(event)),
            blobs: event.blobs(),
            expected,
        };
        exchange(self, E::TOPIC, Interface::Producer, append).await
    }

    /// Removes `key` from `E`'s topic: publishes an event with no value, and returns its offset.
    async fn remove<E: Event>(&self, key: &E::Key) -> Result<u64> {
        const {
            assert!(
                imports(Self::IMPORTS, E::TOPIC, Interface::Producer),
                "the world does not import the `producer` of the event's topic"
            )
        };
        let append = log::Append {
            key: encode(key),
            value: None,
            blobs: Vec::new(),
            expected: log::Expected::Any,
        };
        exchange(self, E::TOPIC, Interface::Producer, append).await?.map_err(refused)
    }

    /// Returns the newest event of `key`, or `None` where the key holds none.
    async fn get<E: Event>(&self, key: &E::Key) -> Result<Option<Record<E>>> {
        const {
            assert!(
                imports(Self::IMPORTS, E::TOPIC, Interface::Reader),
                "the world does not import the `reader` of the event's topic"
            )
        };
        let get = log::Get { key: encode(key) };
        let record = exchange(self, E::TOPIC, Interface::Reader, get).await?;
        record.map(log::Record::decode).transpose()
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
        let list = log::List { after: after.map(encode), limit };
        decoded(exchange(self, E::TOPIC, Interface::Reader, list).await?)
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
        let range = log::Range { after, limit, wait: false };
        decoded(exchange(self, E::TOPIC, Interface::Reader, range).await?)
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
        let range = log::Range { after, limit, wait: true };
        decoded(exchange(self, E::TOPIC, Interface::Reader, range).await?)
    }

    /// Takes the next events of `E`'s topic for the sender's consumer, at most `limit`.
    ///
    /// Waits for an event, and returns none where none came or another replica of the consumer
    /// holds its position.
    /// [`component!`] calls it for each topic a world consumes, and hands each event to the
    /// function the topic is routed to.
    async fn poll<E: Event>(&self, limit: u32) -> Result<Vec<Record<E>>> {
        const {
            assert!(
                imports(Self::IMPORTS, E::TOPIC, Interface::Consumer),
                "the world does not import the `consumer` of the event's topic"
            )
        };
        let poll = log::Poll { limit };
        decoded(exchange(self, E::TOPIC, Interface::Consumer, poll).await?)
    }

    /// Commits the event at `offset` for the sender's consumer with the `result` of handling it.
    async fn commit<E: Event>(&self, offset: u64, result: Result<()>) -> Result<()> {
        const {
            assert!(
                imports(Self::IMPORTS, E::TOPIC, Interface::Consumer),
                "the world does not import the `consumer` of the event's topic"
            )
        };
        let commit = log::Commit { offset, result };
        exchange(self, E::TOPIC, Interface::Consumer, commit).await
    }
}

/// Sends the operation `request` on the import `interface` of `package` as its package's wire
/// type, and returns its response.
pub(crate) async fn exchange<C, R>(
    client: &C,
    package: &str,
    interface: Interface,
    request: R,
) -> Result<R::Response>
where
    C: Client + ?Sized,
    R: Request,
{
    let request = encode(&R::Package::from(request));
    decode(&client.send_bytes(package, interface, request).await?)
}

/// Returns the events of raw records, decoded as `E`'s.
fn decoded<E: Event>(records: Vec<log::Record>) -> Result<Vec<Record<E>>> {
    records.into_iter().map(log::Record::decode).collect()
}

/// Returns the error of an unconditional append that `log` refused.
fn refused(conflict: log::Conflict) -> Error {
    Error::Reject(format!("unconditional append refused at {:?}", conflict.0))
}

/// Returns whether `imports` lists the import `interface` of `package`, or is `None`.
pub(crate) const fn imports(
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
/// Returns [`Error::Reject`] where they are not postcard of a `T`, or hold bytes after it.
pub fn decode<T: DeserializeOwned>(bytes: &[u8]) -> Result<T> {
    let (value, rest) = postcard::take_from_bytes(bytes)
        .map_err(|error| Error::Reject(format!("undecodable: {error}")))?;
    if !rest.is_empty() {
        return Err(Error::Reject(format!("undecodable: {} bytes after the value", rest.len())));
    }
    Ok(value)
}

/// Returns the structural hash of `T`: of its fields' names and types, in order.
///
/// A test beside each request, response and event pins its hash, so a change of shape fails a
/// test until the package's major version changes with it.
pub const fn schema_hash<T: Schema + ?Sized>() -> [u8; 8] {
    postcard_schema::key::Key::for_path::<T>("").to_bytes()
}

#[cfg(test)]
mod tests {
    use expect_test::expect;

    use super::*;

    #[test]
    fn a_principal_is_written_and_parsed() {
        let principals = [
            Principal::Component(Placement { component: "log".into(), host: "exeter".into() }),
            Principal::Person("alice@example.org".into()),
            Principal::Anonymous,
        ];
        for principal in principals {
            assert_eq!(principal.to_string().parse::<Principal>(), Ok(principal));
        }
        assert_eq!(
            Principal::Component(Placement { component: "log".into(), host: "exeter".into() })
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
    fn schemas() {
        expect![[r#"
            Principal 25a80edab43b88ae
            Placement 2db939e9575e3023
            Import 9680552c4c0e515d
            Error 85f31568386043f4
        "#]].assert_eq(&schemas!(Principal, Placement, Import, Error));
    }
}
