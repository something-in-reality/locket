//! The locket's accounts at Cloudflare, GitHub, Google Cloud and Resend: [`Accounts`], the
//! [`Provider`](provider::Provider) that holds them to what the locket requires, and
//! [`Compute`], the [`Driver`](provider::Driver) of the machines of kind `google-cloud`.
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
//! An account's file is its provider's grammar ([`cloudflare`], [`github`], [`google_cloud`],
//! [`resend`]), and states what is declared of the account and is no host's requirement: a zone's
//! settings, an organization and its repositories, a team's domains. A file that breaks it is
//! refused, naming the file ([`Error`]).
//!
//! # From requirements to objects
//!
//! What the locket requires ([`provider::Required`]) becomes objects by one mapping:
//!
//! | Requirement | Objects |
//! |---|---|
//! | A host's name | An address record of the host's address, in the zone that holds the name; the host's address is a Compute Engine static address, so the host's machine is of kind `google-cloud` |
//! | A record | The record, in the zone that holds its name |
//! | A host's ports | The firewall rule of the host's instance |
//! | A host's bucket | A Cloud Storage bucket, `<project>-<locket>-<host>-<name>`, written by the federated principal `<host>-<name>` of the locket's workload identity pool, which admits a token the host's P-256 key of the bucket's name signs |
//! | The locket's bucket, `[locket] bucket = { google-cloud = { project } }` | The bucket `<project>-<locket>`, written by the service account its store hosts' instances run as |
//!
//! The project of a host's bucket is the locket's bucket's, else the one project `accounts/`
//! declares. A host's machine of kind `google-cloud` adds its network, address, firewall rule,
//! snapshot schedule and instance to its project. A record is marked as its locket's and the
//! host's that requires it, `locket <id> <host>`, or the locket's, `locket <id>`, by its comment;
//! each Resend domain adds the records Resend lists of it to its zone. A requirement no account
//! holds is left out of the plan's `satisfies`, with a note saying why; two hosts requiring one
//! name, or a record at a name another host requires, are refused.
//!
//! # Plan and apply
//!
//! Each provider's kinds of object are read, planned and changed by one engine: what is
//! declared is made, and what the locket made and nothing declares is removed, retired or kept
//! as its kind says. An object is keyed by what the declaration states of it, so planning again
//! after an interrupted apply finds what the apply made. A plan whose account fails to read fails
//! whole; in an apply a failed change stops the later changes of its kind and of each kind after
//! it in its account, and the other accounts go on.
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
pub use http::Failure;
