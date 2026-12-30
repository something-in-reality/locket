//! Events, the log that orders them, and the configuration of a locket.
//!
//! An [`Event`] sets the value of a [`Key`]. The [`Log`] keeps all events in one order, and has two
//! operations on them: [`read`](Log::read) returns a [`Page`] of events, and
//! [`append`](Log::append) adds a [`Batch`] of them. Large contents are blobs, which have two more:
//! [`store`](Log::store) and [`load`](Log::load).
//!
//! # Examples
//!
//! A host switches to the system of each configuration, and publishes the outcome:
//!
//! ```
//! use locket_core::{
//!     Batch, Configuration, HostName, Log, Outcome, PublicKey, Record, Signed, Switched, System,
//! };
//!
//! # async fn switch(system: &System) -> Outcome { Outcome::Switched }
//! async fn run(
//!     log: &impl Log,
//!     locket: &PublicKey,
//!     host: &HostName,
//! ) -> Result<(), Box<dyn std::error::Error>> {
//!     let mut after = None;
//!     loop {
//!         let page = log.read(&[Signed::<Configuration>::key("")], after).await;
//!         if let Some(event) = page.events.last()
//!             && let Some(signed) = event.decode::<Signed<Configuration>>()?
//!             && let Configuration { number, hosts, .. } = signed.verify(locket)?
//!             && let Some(system) = hosts.get(host)
//!         {
//!             let outcome = switch(system).await;
//!             let mut batch = Batch::after(page.position);
//!             batch.publish(host, Some(&Switched { number, outcome }));
//!             log.append(batch).await?;
//!         }
//!         after = Some(page.position);
//!     }
//! }
//! ```

mod configuration;
#[cfg(feature = "contract")]
#[expect(clippy::unwrap_used, reason = "a test panics if it fails")]
pub mod contract;
mod credential;
mod encoding;
mod event;
mod key;
mod log;
mod records;

pub use configuration::{
    App, AppName, Archive, Argument, Configuration, Declared, HostName, InvalidName, Route, System,
    Target, is_private,
};
pub use credential::{Credential, Storage};
pub use encoding::{Blob, DecodeError, Digest, Encoded, Signed};
pub use event::{Author, Call, Event, Input, Record};
pub use key::{DecryptError, Encrypted, PublicKey, SecretKey, derive_key, relay_token};
pub use locket_protocol::{Key, Position};
pub use log::{AppendError, Batch, Log, Page, load_into, publish};
pub use records::{
    Address, Answer, Command, Connected, Entry, Failed, FailedUnit, Handled, Machine, Outcome,
    Output, Request, Running, Saved, Step, StepKind, Switched,
};
