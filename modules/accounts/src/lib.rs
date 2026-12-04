//! The locket's accounts at Cloudflare, GitHub, Google Cloud and Resend.
//!
//! [`Accounts`] is the [`Provider`](provider::Provider) that holds every account of `accounts/`
//! to what the locket requires; [`Accounts::open`] reads the directory and opens each provider's
//! token. [`Compute`] is the [`Driver`](provider::Driver) of the machines of kind `google-cloud`,
//! and [`Costs`] what they cost.
//!
//! # Files
//!
//! `accounts/` is this module's directory, handed over whole by `declaration::Accounts`:
//!
//! ```text
//! accounts/
//! ├── cloudflare/
//! │   ├── token.secret                    # the provider's one sealed token
//! │   ├── example.com.toml                # a zone: its settings and bot management
//! │   └── <account-id>.toml               # the Cloudflare account: its R2 buckets
//! ├── github/<owner>.toml                 # an organization or a user: settings, members, repositories
//! ├── google-cloud/<project>.toml         # a project: its number, its billing export
//! └── resend/<team>.toml                  # a team: its sending domains
//! ```
//!
//! An account's file is its provider's grammar and states what the account holds of its own: a
//! zone's settings, an organization and its repositories, a team's domains. A file that breaks it
//! is refused, naming the file ([`Error`]).
//!
//! # Modules
//!
//! `locket` maps what the locket requires onto objects: a name to an address record of its host's
//! address, a record to a record in the zone that holds it, a host's ports to its instance's
//! firewall rule, and a host's bucket to a Cloud Storage bucket and the workload identity that
//! writes it. A requirement no account holds is left out of the plan's `satisfies`, and its
//! `unmet` says why.
//!
//! `engine` reads, plans and applies every provider's objects over typed kinds: what is declared
//! is made, and what the locket made and nothing declares is removed, retired or kept as its kind
//! says. A plan whose account fails to read fails whole; in an apply a failed change stops the
//! later changes of its kind and of each kind after it in its account, and the other accounts go
//! on. `cloudflare`, `github`,
//! `google_cloud` and `resend` are each a provider's grammar, client and kinds; `http` holds what
//! their clients share, and [`Failure`] with its [`Refusal`].
//!
//! # Examples
//!
//! ```no_run
//! use identity::{Root, Seed};
//! use provider::Provider as _;
//!
//! # async fn plan(required: &provider::Required) -> Result<(), Box<dyn std::error::Error>> {
//! let root = Seed::<Root>::read("root.seed")?;
//! let directory = declaration::Accounts::read("infrastructure")?;
//! let accounts = accounts::Accounts::open(&directory, &root)?;
//! let plan = accounts.plan(required).await?;
//! for change in &plan.changes {
//!     println!("{change}");
//! }
//! # Ok(())
//! # }
//! ```

mod accounts;
mod cloudflare;
mod dns;
mod engine;
mod error;
mod files;
mod github;
pub mod google_cloud;
mod http;
mod locket;
mod mark;
mod resend;
#[cfg(test)]
mod test_utils;

pub use accounts::Accounts;
pub use error::Error;
pub use google_cloud::{Compute, Costs};
pub use http::{Cause, Failure, Refusal};
