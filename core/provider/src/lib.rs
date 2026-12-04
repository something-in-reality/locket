//! What the locket requires of the world outside it, and the providers and drivers that hold the
//! world to it.
//!
//! Evaluation states each host's [`Requirements`]; `build` gathers them, the locket's name and
//! id, and each host's `machine` [`Table`], whose grammar is its kind's, into [`Required`].
//!
//! - A [`Provider`] plans and applies the changes that hold its accounts to [`Required`]. Each
//!   [`Plan`] names the [`Requirement`]s it satisfies, and why it does not satisfy the others it
//!   could; [`Required::unmet`] returns those none does.
//! - A [`Driver`] plans and makes the machines of its kind as [`Change`]s, reporting each
//!   [`Stage`] it waits on, and reaches them and their consoles. [`Existing`] is the driver of a
//!   machine that exists already. A machine a driver creates boots an [`Image`] with the host's
//!   credential ([`Boot`]).
//! - [`Sessions`] runs a command on a host of the locket over its SSH, for a driver whose
//!   machines another host holds.
//!
//! The traits are object-safe through [`async_trait`](mod@async_trait), so `deploy` holds each as
//! a `Box<dyn _>` by kind, and every future is `Send`.
//!
//! # Examples
//!
//! ```
//! use provider::Requirements;
//!
//! let required: Requirements = serde_json::from_str(r#"{
//!     "names": ["mail.example.com"],
//!     "records": [{ "name": "example.com", "type": "MX", "value": "10 mail.example.com" }],
//!     "ports": { "tcp": [{ "start": 25, "end": 25 }] }
//! }"#)?;
//! assert_eq!(required.names.len(), 1);
//! assert_eq!(required.ports.tcp, [25..=25]);
//! # Ok::<(), serde_json::Error>(())
//! ```

mod driver;
mod error;
mod image;
mod plan;
mod required;
mod requirements;
mod session;

pub use async_trait::async_trait;
pub use driver::{Boot, Driver, Existing, Machines, Reach, ReadWrite, Stage};
pub use error::{BoxError, Error, Result};
pub use image::{Image, volume};
pub use plan::{Action, Change, Outcome, Plan, Reason, Refused};
pub use required::{Host, Locket, Required, Requirement, Table};
pub use requirements::{Bucket, DomainName, Ports, Record, RecordType, Requirements, Value};
pub use session::{Child, Sessions};

/// Holds accounts outside the locket to what it requires: what a requirement states is made, and
/// what the provider made for this locket and no requirement states is removed.
#[async_trait]
pub trait Provider: Send + Sync {
    /// Returns the provider's name, as `deploy` prints it beside its changes.
    fn name(&self) -> &'static str;

    /// Reads what the accounts hold and returns the changes that make them what `required`
    /// states, and the requirements the plan satisfies.
    ///
    /// # Errors
    ///
    /// [`Error::Unavailable`] when an account does not answer, [`Error::Refused`] when it or its
    /// file refuses what is asked of it.
    async fn plan(&self, required: &Required) -> Result<Plan>;

    /// Makes the changes of `plan`, one the owner saw, reporting each as it ends.
    ///
    /// The accounts are read and planned again: a change is made where the new plan holds it as
    /// `plan` does, and reported [`Outcome::Left`] where it does not.
    ///
    /// # Errors
    ///
    /// As [`Provider::plan`], when the accounts cannot be read again; a change that fails is an
    /// [`Outcome::Failed`].
    async fn apply(
        &self,
        required: &Required,
        plan: &Plan,
        report: &mut (dyn for<'c> FnMut(&'c Change, &'c Outcome) + Send),
    ) -> Result<()>;
}
