//! The portable mesh: identity, endpoint, dispatch. The NixOS daemon and the
//! embedded firmware both stand on this crate, so nothing in it touches a
//! filesystem, spawns a process, or knows what NixOS is.

pub mod dispatch;
pub mod endpoint;
pub mod identity;

pub use dispatch::{AcceptError, Handlers, ProtocolHandler, Router};
pub use endpoint::{Connection, Endpoint, bind, dial};
pub use identity::{
    EndpointId, SecretKey, endpoint_id, endpoint_key, log_member_key, log_root_key,
    nix_signing_key, secret_identity, secret_recipient,
};
