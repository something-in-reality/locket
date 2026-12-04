//! The network: the one way a principal of the locket joins it.
//!
//! The daemon and a unit each take an [`Endpoint`] from their credential
//! ([`Endpoint::builder`]): an iroh endpoint under the principal's key, on iroh's n0 relays and
//! the locket's relay, with iroh's default crypto provider. A `locket` process takes one under a key of its own
//! ([`Builder::new`]), and presents the locket's signature to each peer before it connects
//! ([`Builder::present`]).
//!
//! The endpoint asks its [`Admit`] of each connection it accepts, naming the peer and the
//! protocol ([`Alpn`]), admits none without one, and closes one refused with [`NOT_ADMITTED`]
//! before any protocol reads it; the peer's request fails with [`Error::Refused`]
//! ([`is_refused`]). It serves its protocols on iroh's router ([`Endpoint::router`]), and
//! connects to a peer waiting no longer than [`ANSWER`].
//!
//! `net` knows no record: `control::admission` implements [`Admit`], and the log, the blob store
//! and SSH are each one protocol served on an endpoint.
//!
//! # Examples
//!
//! ```no_run
//! use identity::{Credential, Unit};
//! use net::{Alpn, Endpoint};
//!
//! # async fn reach(credential: Credential<Unit>, peer: identity::EndpointId) -> net::Result<()> {
//! let endpoint = Endpoint::builder(&credential).bind().await?;
//! let connection = endpoint.connect(peer, &Alpn::from_static("locket/http/1")).await?;
//! # Ok(())
//! # }
//! ```

use std::time::Duration;

mod alpn;
mod backoff;
mod dial;
mod endpoint;
mod error;

pub use alpn::Alpn;
pub use backoff::Backoff;
pub use endpoint::{Admit, Builder, Endpoint, NOT_ADMITTED, PRESENTED, is_refused};
#[cfg(feature = "test-utils")]
pub use endpoint::{Localhost, Loopback, Open};
pub use error::{Error, Result};

/// The longest a principal waits for a peer's answer: a connection, or a request's first answer.
pub const ANSWER: Duration = Duration::from_secs(30);

/// The UDP port a host's endpoint binds on IPv4, which the host's firewall opens.
///
/// It lets a peer behind an address-dependent NAT reach a host with a public address directly,
/// once the relay has told the peer the address. IANA assigns it to no service, and it is below
/// the ephemeral port ranges of Linux and macOS.
pub const PORT: u16 = 23566;
