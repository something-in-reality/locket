//! The log service, durable truth: the client that reaches the broker, the
//! fold every reader of the log is, and (in `nix/`) the module that runs the
//! broker. Payloads are `belmont.v1` messages, each on the one topic its type
//! binds.
//!
//! The broker is adapted on the host that runs it: a log host's own daemon
//! uses the loopback socket ([`LOCAL`]) under the [`Account`] that host's
//! units share; every other host uses the same wire over the mesh on
//! [`ALPN`], which [`Bridge`] carries to that socket.
//!
//! # Examples
//!
//! ```no_run
//! use belmont_log::{At, Fold, Log};
//! use protocol::Event;
//!
//! # async fn read(at: At) -> belmont_log::Result<()> {
//! let log = Log::open(at).await?;
//! let seen = Fold::new(Vec::new())
//!     .on::<Event>(|seen: &mut Vec<Event>, record| seen.push(record.payload))
//!     .replay(&log)
//!     .await?;
//! println!("{} events", seen.len());
//! # Ok(())
//! # }
//! ```

mod bridge;
mod client;
mod dial;
mod error;
#[cfg(feature = "fixture")]
pub mod fixture;
mod fold;
mod mesh;

pub use bridge::Bridge;
pub use client::{ALPN, Account, At, LOCAL, Log, Published, Record, STREAM, Watermark};
pub use dial::{Dial, rounds};
pub use error::{Error, Result};
pub use fold::{Fold, Latest, Position};
