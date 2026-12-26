//! The network of a locket: the iroh endpoint of a host, and the streams between hosts.
//!
//! - [`Log`] is the interface of the log. A [`Client`] implements it for the log of another host or
//!   of the host itself.
//! - [`Net`] is the endpoint. It serves a [`Log`] to the peers that the newest deployment allows.
//! - [`serve_socket`] serves a [`Log`] to the processes of the host.

mod client;
mod log;
mod net;
mod server;
mod wire;

pub use client::Client;
pub use iroh::endpoint::BindError;
pub use log::{Contents, Error, Log};
pub use net::Net;
pub use server::serve_socket;
