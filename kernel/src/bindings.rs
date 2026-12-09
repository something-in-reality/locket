//! The interfaces the kernel and its native components share, as wasmtime's bindgen generates
//! them: `locket:component`'s `error`, `locket:proc`, and the resources of `locket:keyvalue/store`
//! and `locket:messaging/types`, which the kernel mints where it tells a watcher or hands a
//! consumer ([`Kernel::tell`](crate::Kernel::tell), [`Kernel::hand`](crate::Kernel::hand)), and
//! `log` serves.
//!
//! A native component's bindgen of an interface that uses these names them in its `with`:
//! `"locket:keyvalue/store": kernel::bindings::keyvalue::store`.

use schema::Topic;

#[allow(
    unreachable_pub,
    missing_docs,
    missing_debug_implementations,
    dead_code,
    clippy::all,
    reason = "bindgen generates the items and documents what the WIT documents"
)]
mod generated {
    wasmtime::component::bindgen!({
        path: [
            "../locket/wit/component.wit",
            "../locket/wit/proc.wit",
            "../locket/wit/keyvalue",
            "../locket/wit/messaging",
        ],
        inline: "
            package local:kernel;

            world kernel {
                import locket:proc/proc@1.0.0;
                import locket:keyvalue/store@0.1.0;
                import locket:messaging/types@0.1.0;
                export locket:keyvalue/watcher@0.1.0;
                export locket:messaging/incoming-handler@0.1.0;
            }
        ",
        imports: { default: trappable },
        with: {
            "locket:keyvalue/store.bucket": crate::bindings::Bucket,
            "locket:messaging/types.client": crate::bindings::Client,
            "locket:messaging/types.message": crate::bindings::Message,
        },
    });
}

pub use generated::exports::locket::keyvalue::watcher;
pub use generated::exports::locket::messaging::incoming_handler;
pub use generated::locket::component;
pub use generated::locket::keyvalue;
pub use generated::locket::messaging;
pub use generated::locket::proc;

/// `locket:keyvalue/store`'s `bucket`: the topic it is.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Bucket {
    /// The topic.
    pub topic: Topic,
}

/// `locket:messaging/types`'s `client`: a connection to the log, the one service a client
/// connects to whatever its name.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Client;

/// `locket:messaging/types`'s `message`: the topic it was received on, its data, and what
/// describes it.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Message {
    /// The topic it was received on.
    pub topic: Option<String>,
    /// Its data.
    pub data: Vec<u8>,
    /// Its media type.
    pub content_type: Option<String>,
    /// What describes it, each a key and a value.
    pub metadata: Option<Vec<(String, String)>>,
}

impl From<schema::Error> for component::types::Error {
    fn from(error: schema::Error) -> component::types::Error {
        match error {
            schema::Error::Retry(reason) => component::types::Error::Retry(reason),
            schema::Error::Reject(reason) => component::types::Error::Reject(reason),
        }
    }
}

impl From<component::types::Error> for schema::Error {
    fn from(error: component::types::Error) -> schema::Error {
        match error {
            component::types::Error::Retry(reason) => schema::Error::Retry(reason),
            component::types::Error::Reject(reason) => schema::Error::Reject(reason),
        }
    }
}
