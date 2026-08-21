//! The portable mesh: bind, dial, route. The NixOS daemon and the embedded
//! firmware both stand on this crate, so nothing in it touches a filesystem,
//! spawns a process, or knows what NixOS is. Identity is the `identity`
//! crate's: a key or an endpoint id is named from there, never from here, and
//! this crate carries the keys it is handed.
//!
//! # Examples
//!
//! ```no_run
//! use identity::SecretKey;
//! use mesh::Handlers;
//!
//! # async fn serve(key: SecretKey) -> Result<(), Box<dyn std::error::Error>> {
//! let endpoint = mesh::bind(key, 0).await?;
//! let router = Handlers::new().serve(endpoint)?;
//! router.shutdown().await?;
//! # Ok(())
//! # }
//! ```

pub mod dispatch;
pub mod endpoint;
mod error;

pub use dispatch::{AcceptError, Handlers, ProtocolHandler, Router};
pub use endpoint::{Connection, Endpoint, EndpointAddr, RecvStream, SendStream, bind, dial};
pub use error::{Error, Result};
