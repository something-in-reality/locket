//! The portable mesh: bind, dial, route. The NixOS daemon and the embedded
//! firmware both stand on this crate, so nothing in it touches a filesystem,
//! spawns a process, or knows what NixOS is. Identity is the `identity`
//! crate's — a key or an endpoint id is named from there, never from here;
//! this crate carries the keys it is handed.

pub mod dispatch;
pub mod endpoint;

pub use dispatch::{AcceptError, Handlers, ProtocolHandler, Router};
pub use endpoint::{Connection, Endpoint, EndpointAddr, RecvStream, SendStream, bind, dial};
