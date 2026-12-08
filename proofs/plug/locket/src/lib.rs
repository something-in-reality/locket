//! The plug's Rust side: the types of `locket:plug/types`, [`Request`] and [`Event`], their
//! schema hashes, and what [`component!`] expands to.
//!
//! The bytes a plug function carries are postcard of a type both ends share. A request names the
//! component that answers it ([`Request::COMPONENT`]), an event its topic ([`Event::TOPIC`]),
//! each as `<namespace>:<name>@<major>`.

use std::future::Future;

pub use macros::component;
pub use postcard_schema::Schema;
use postcard_schema::key::Key;
use serde::Serialize;
use serde::de::DeserializeOwned;

mod bindings {
    wit_bindgen::generate!({
        path: "plug.wit",
        world: "locket:plug/plug",
        generate_all,
        generate_unused_types: true,
    });
}

/// `locket:plug/types`, as wit-bindgen generates it.
pub mod plug {
    pub use crate::bindings::locket::plug::types::*;
}

pub use plug::{Blob, Caller, Placement, Published, Refusal};

/// The WIT of `locket:plug@1.0.0`.
pub const PLUG_WIT: &str = include_str!("../plug.wit");

/// A request of a component, and the type of its reply.
pub trait Request: Serialize + DeserializeOwned + Schema {
    /// The component that answers it, by its package's name and major: `ns:pkg@major`.
    const COMPONENT: &'static str;
    /// The reply.
    type Reply: Serialize + DeserializeOwned + Schema;
}

/// An event of a topic, and the type of its key.
pub trait Event: Serialize + DeserializeOwned + Schema {
    /// The topic, by its package's name and major: `ns:pkg@major`.
    const TOPIC: &'static str;
    /// The key a topic's table holds its newest event by.
    type Key: Serialize + DeserializeOwned + Schema;
    /// Returns the event's key.
    fn key(&self) -> Self::Key;
}

/// An event of `E`'s topic as the log holds it, decoded.
#[derive(Debug)]
pub struct Record<E: Event> {
    pub offset: u64,
    pub time: u64,
    pub author: Caller,
    pub key: E::Key,
    /// The event; none where it removes its key.
    pub value: Option<E>,
    pub blobs: Vec<Blob>,
}

/// Returns the hash of a request's schema and its reply's: FNV-1a over postcard-schema's
/// description of the pair, as `postcard_schema::key::Key` computes it.
pub const fn request_hash<R: Request>() -> [u8; 8] {
    Key::for_path::<(R, R::Reply)>("").to_bytes()
}

/// Returns the hash of an event's schema and its key's.
pub const fn event_hash<E: Event>() -> [u8; 8] {
    Key::for_path::<(E::Key, E)>("").to_bytes()
}

/// The kind of a type a component carries, in the records [`component!`] writes.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[repr(u8)]
pub enum Carried {
    Asked = 0,
    Answered = 1,
    Published = 2,
    Read = 3,
    Handled = 4,
}

impl Carried {
    /// Returns the kind its byte names.
    pub fn from_byte(byte: u8) -> Option<Carried> {
        Some(match byte {
            0 => Carried::Asked,
            1 => Carried::Answered,
            2 => Carried::Published,
            3 => Carried::Read,
            4 => Carried::Handled,
            _ => return None,
        })
    }
}

/// The custom section [`component!`] writes a record to for each type a component answers or
/// handles: its kind, its hash, the length of its name, and its name.
pub const SECTION: &str = "locket:plug";

/// The bytes before a record of a type a component asks, publishes or reads, in its data.
pub const MARK: [u8; 16] = *b"\0locket:plug:rec";

/// The length of a name in a marked record, padded with zeroes.
pub const MARKED_NAME: usize = 64;

/// The length of a marked record: the mark, the kind, the hash, and the padded name.
pub const MARKED: usize = MARK.len() + 1 + 8 + MARKED_NAME;

#[doc(hidden)]
pub mod __private {
    use super::*;

    pub use postcard;
    pub use wit_bindgen;
    #[cfg(target_arch = "wasm32")]
    pub use wasip3;

    /// The module `with` maps `locket:plug/types` to in a component's bindings.
    pub mod types {
        pub use crate::bindings::locket::plug::types::*;
    }

    /// Returns whether `a` and `b` are equal, in a const context.
    pub const fn str_eq(a: &str, b: &str) -> bool {
        let (a, b) = (a.as_bytes(), b.as_bytes());
        if a.len() != b.len() {
            return false;
        }
        let mut i = 0;
        while i < a.len() {
            if a[i] != b[i] {
                return false;
            }
            i += 1;
        }
        true
    }

    /// Returns whether `names` holds `name`, in a const context.
    pub const fn contains(names: &[&str], name: &str) -> bool {
        let mut i = 0;
        while i < names.len() {
            if str_eq(names[i], name) {
                return true;
            }
            i += 1;
        }
        false
    }

    /// Returns the record of a type a component answers or handles, for [`SECTION`]: `N` is
    /// `10 + name.len()`.
    pub const fn record<const N: usize>(kind: Carried, name: &str, hash: [u8; 8]) -> [u8; N] {
        let name = name.as_bytes();
        assert!(N == 10 + name.len() && name.len() < 256, "a record's length is 10 and its name's");
        let mut record = [0; N];
        record[0] = kind as u8;
        let mut i = 0;
        while i < 8 {
            record[1 + i] = hash[i];
            i += 1;
        }
        record[9] = name.len() as u8;
        let mut i = 0;
        while i < name.len() {
            record[10 + i] = name[i];
            i += 1;
        }
        record
    }

    /// Returns the marked record of a type a component asks, publishes or reads.
    pub const fn marked(kind: Carried, name: &str, hash: [u8; 8]) -> [u8; MARKED] {
        let name = name.as_bytes();
        assert!(name.len() <= MARKED_NAME, "a marked record's name is at most 64 bytes");
        let mut record = [0; MARKED];
        let mut i = 0;
        while i < MARK.len() {
            record[i] = MARK[i];
            i += 1;
        }
        record[MARK.len()] = kind as u8;
        let mut i = 0;
        while i < 8 {
            record[MARK.len() + 1 + i] = hash[i];
            i += 1;
        }
        let mut i = 0;
        while i < name.len() {
            record[MARK.len() + 9 + i] = name[i];
            i += 1;
        }
        record
    }

    /// Keeps `record` in the component's data, where a deploy tool reads it.
    #[inline(always)]
    pub fn mark(record: &'static [u8; MARKED]) {
        core::hint::black_box(record);
    }

    /// Returns the hash of the request `f` takes, which `component` answers; fails to evaluate
    /// for a request of another component.
    pub const fn answered<R, F, Fut>(_: &F, component: &str) -> [u8; 8]
    where
        R: Request,
        F: FnOnce(Caller, R) -> Fut,
    {
        assert!(
            str_eq(R::COMPONENT, component),
            "the function routed to `answer` takes a request of another component"
        );
        request_hash::<R>()
    }

    /// Returns the hash of the event `f` takes, of `topic`; fails to evaluate for an event of
    /// another topic.
    pub const fn handled<E, F, Fut>(_: &F, topic: &str) -> [u8; 8]
    where
        E: Event,
        F: FnOnce(Record<E>) -> Fut,
    {
        assert!(
            str_eq(E::TOPIC, topic),
            "the function routed to `handle` takes an event of another topic"
        );
        event_hash::<E>()
    }

    /// Returns `value`'s postcard.
    pub fn encode<T: Serialize>(value: &T) -> Vec<u8> {
        postcard::to_allocvec(value).expect("postcard encodes to a vector")
    }

    /// Returns the value `bytes` are postcard of, or a `reject` refusal.
    pub fn decode<T: DeserializeOwned>(bytes: &[u8]) -> Result<T, Refusal> {
        postcard::from_bytes(bytes).map_err(|error| Refusal::Reject(format!("undecodable: {error}")))
    }

    /// Decodes `event` of `E`'s topic.
    pub fn decode_event<E: Event>(event: plug::Event) -> Result<Record<E>, Refusal> {
        Ok(Record {
            offset: event.offset,
            time: event.time,
            author: event.author,
            key: decode(&event.key)?,
            value: event.value.as_deref().map(decode).transpose()?,
            blobs: event.blobs,
        })
    }

    /// Answers `request` from `caller` with `f`.
    pub async fn answer<R, F, Fut>(caller: Caller, request: Vec<u8>, f: F) -> Result<Vec<u8>, Refusal>
    where
        R: Request,
        F: FnOnce(Caller, R) -> Fut,
        Fut: Future<Output = Result<R::Reply, Refusal>>,
    {
        let reply = f(caller, decode(&request)?).await?;
        Ok(encode(&reply))
    }

    /// Handles `event` with `f`.
    pub async fn handle<E, F, Fut>(event: plug::Event, f: F) -> Result<(), Refusal>
    where
        E: Event,
        F: FnOnce(Record<E>) -> Fut,
        Fut: Future<Output = Result<(), Refusal>>,
    {
        f(decode_event(event)?).await
    }
}
