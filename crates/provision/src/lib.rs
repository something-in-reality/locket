//! provision: the owner's services, declared in `services/`, compared with what each account
//! holds, and changed to agree, by `belmont apply`. belmont keeps no record of them.
//!
//! A provider is the company whose API holds an account; an account is the owner's zone,
//! Cloudflare account, organisation, domain or project there. A provider's accounts are the
//! directories under `services/<provider>/`, at the declaration's root, beside the
//! provider's one sealed token, `token.secret`. An account's `default.toml` holds its own settings
//! and each other `<name>.toml` one resource of it, named by its file: a Cloudflare zone's
//! settings and bot management and its groups of records; a Cloudflare account's R2 buckets; a
//! GitHub owner's settings, members and shared repository settings, and its repositories with
//! their deploy keys; a Resend domain; a Google Workspace domain's administrator, and its users
//! and groups. A Google Cloud project declares nothing of its own: the cluster's cloud hosts
//! declare its resources ([`Declaration::with_hosts`]), an instance per host with its network,
//! address and firewall rule.
//!
//! [`Declaration`] holds the accounts and the resources they declare. [`Declaration::open`] takes
//! each provider's token, which `declaration` opens under the root seed, into [`Accounts`], with
//! the source of the cloud hosts' boot disks ([`Images`]).
//! [`Accounts::plan`] reads what each account holds and decides, as [`Plan::new`], each
//! resource's [`Change`]: declared and agreeing, nothing; differing, an update or, for a field
//! only a new object takes, a replacement; declared and not held, a creation; held, not declared
//! and of a kind the provider creates on request, undeclared and left alone; a name two held
//! objects share, failed. A field a kind defaults is declared where the declaration leaves it
//! out. A resource is identified by its kind and name, so planning again after a failed or
//! interrupted pass finds what the pass made. The plan's [`Question`]s, each of one resource, ask
//! before a removal, a replacement and a change that destroys or discloses something; its notes
//! hold what a provider says of an account or a resource, what the providers' answers hold that
//! belmont does not read, and a creation that may be a rename of an undeclared resource. A
//! resource whose own read fails is failed, and the rest of its account is planned. [`Accounts::pass`] plans again, then makes each account's
//! changes that are still the ones shown, as steps in one order, an account stopping at its first
//! change that fails.
//!
//! # Examples
//!
//! The plan of a declared repository against an owner that holds another:
//!
//! ```
//! use std::collections::BTreeMap;
//!
//! use provision::{Change, Declaration, Held, Kind, Listed, Plan, Provider, Source, github};
//!
//! let declaration = Declaration::new([Source {
//!     provider: "github",
//!     account: "012-dev",
//!     default: "",
//!     files: BTreeMap::from([("website", "description = \"012.dev\"")]),
//! }])?;
//! let old = Listed {
//!     kind: Kind::Github(github::Kind::Repository { name: "old".into() }),
//!     id: "7".into(),
//!     fields: BTreeMap::new(),
//! };
//! let accounts = BTreeMap::from([(String::from("012-dev"), Ok(vec![old].into()))]);
//! let held = Held::from([(Provider::Github, Ok(accounts))]);
//! let plan = Plan::new(declaration.resources(), &held);
//! let lines: Vec<String> = plan
//!     .entries()
//!     .iter()
//!     .map(|entry| format!("{} {}", entry.resource, entry.word()))
//!     .collect();
//! assert_eq!(
//!     lines,
//!     ["github/012-dev/repository/website new", "github/012-dev/repository/old undeclared"]
//! );
//! assert!(matches!(plan.entries()[0].change, Change::Create(_)));
//! let questions: Vec<String> = plan.questions().map(|question| question.to_string()).collect();
//! assert_eq!(questions, ["archive github/012-dev/repository/old"]);
//! # Ok::<(), Box<dyn std::error::Error>>(())
//! ```

pub mod cloudflare;
mod declaration;
mod error;
#[cfg(test)]
mod fixtures;
pub mod github;
mod google;
pub mod google_cloud;
pub mod google_workspace;
mod http;
mod kind;
mod pass;
mod plan;
mod provider;
pub mod resend;
mod resource;

pub use declaration::{Declaration, SERVICES, Source};
pub use error::{Error, Result};
pub use google_cloud::Images;
pub use http::Failure;
pub use pass::{Accounts, Outcome};
pub use plan::{
    Change, Difference, Entry, Held, Listed, Listing, Note, Plan, Question, Subject, text,
};
pub use resource::{Kind, Provider, Resource};
