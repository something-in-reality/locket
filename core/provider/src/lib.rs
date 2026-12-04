//! What is outside the locket: what it [`Required`] of the world, and the [`Provider`]s and
//! [`Driver`]s that hold the world to it.
//!
//! Evaluation states each host's [`Requirements`]: the names that resolve to it, the DNS records
//! it needs, the ports its firewall admits and the buckets its services write. `build` gathers
//! them with what a provider needs to name things, the locket's name and id, into one
//! [`Required`], and hands each host's `machine = { <kind> = { .. } }` and the locket's
//! `bucket = { <kind> = { .. } }` over as a [`Table`] of the kind's own grammar, which no core
//! crate reads.
//!
//! - A [`Provider`] holds accounts outside the locket, a DNS zone or a cloud project, to what
//!   `Required` states: [`Provider::plan`] reads the accounts and returns a [`Plan`], and
//!   [`Provider::apply`] makes its changes, reporting each [`Outcome`]. A plan says which
//!   [`Requirement`]s it satisfies; [`Required::unmet`] is what no plan does.
//! - A [`Driver`] makes the machines of one kind exist: it observes a host's [`Machine`],
//!   creates one from an [`Image`] and the host's credential, and says how to [`Reach`] it
//!   before it answers on the locket's network. [`Existing`] is the driver of a machine that
//!   exists already, the host that states no `machine`.
//!
//! `deploy` prints a plan's [`Change`]s and counts them by [`Action`], and reads nothing else of
//! them: what a change means is its provider's.
//!
//! Both traits are object-safe through [`async_trait`], so `deploy` holds every provider and
//! driver its binary links as a `Box<dyn _>` by kind; each future is `Send`.
//!
//! # Examples
//!
//! ```
//! use provider::Requirements;
//!
//! let required: Requirements = serde_json::from_str(r#"{
//!     "names": ["mail.example.com"],
//!     "records": [{ "name": "example.com", "type": "MX", "value": "10 mail.example.com" }],
//!     "ports": { "tcp": [{ "from": 25, "to": 25 }] }
//! }"#)?;
//! assert_eq!(required.names.len(), 1);
//! assert_eq!(required.ports.tcp[0].to_string(), "25");
//! # Ok::<(), serde_json::Error>(())
//! ```

mod driver;
mod error;
mod plan;
mod required;
mod requirements;

pub use async_trait::async_trait;
pub use driver::{Driver, Existing, Image, Machine, Reach, ReadWrite};
pub use error::{BoxError, Error, Result};
pub use plan::{Action, Change, Outcome, Plan};
pub use required::{Host, Locket, Required, Requirement, Table};
pub use requirements::{Bucket, DomainName, PortRange, Ports, Record, RecordType, Requirements};

/// Holds accounts outside the locket to what it requires.
///
/// A provider is registered by the cargo feature of `bin/locket` that links it. It reads its own
/// accounts' files from the declaration's `accounts/` directory when it is built, and holds every
/// account it reads to `required`: what a requirement states is made, and what the provider made
/// for this locket and no requirement states is removed.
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
        report: &mut (dyn FnMut(&Change, &Outcome) + Send),
    ) -> Result<()>;
}
