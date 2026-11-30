//! provision: the provider changes a cluster's declaration states, made by `belmont apply`.
//!
//! A provider's accounts are the directories under `providers/<provider>/`, at the infra
//! directory's root and shared by every cluster, beside the provider's one sealed token,
//! `token.secret`. An account's `default.toml` holds its own settings and each other
//! `<name>.toml` one thing of it, named by its file: a Cloudflare zone's settings and bot
//! management and its groups of records; a GitHub owner's settings, members and shared repository
//! settings, and its repositories with their deploy keys; a Resend domain; a Google Workspace
//! domain's administrator, and its users and groups. A host's `instance` table derives its own:
//! the instance, and with `hostname`, a static address, a firewall rule that passes all ingress
//! to the instance, and an `A` record in the declared zone the name ends in.
//!
//! [`Declaration`] holds the accounts and each host's [`Instance`]. [`Declaration::open`] takes
//! each provider's token, which `lock` opens under the root seed, into [`Accounts`], whose
//! [`Accounts::read`] lists each kind the accounts hold. [`Accounts::plan`] reads them and
//! decides, as [`Plan::new`], each resource's [`Change`] from what is declared, what the cluster
//! owns (the fold of [`Provision`] records, [`Provisions`]) and what the providers hold; the
//! plan's [`Question`]s are answered before its pass, and an object held without the cluster's
//! id is adopted when they agree to it. [`Accounts::pass`] makes the changes as steps in one
//! order, appending a [`Provision`] before each call and again with its outcome, and stops at the
//! first change that fails.
//!
//! # Examples
//!
//! The plan of a declaration against an empty fold and accounts that hold nothing:
//!
//! ```
//! use std::collections::{BTreeMap, BTreeSet};
//!
//! use identity::{Root, Seed};
//! use provision::{Change, Declaration, Held, Plan, Provider, Provisions, Source};
//!
//! let cluster = Seed::<Root>::generate().child(&"012".parse()?).id();
//! let instance = toml::from_str(
//!     "google = { machine-type = \"e2-micro\", zone = \"us-west1-b\", boot-disk-size = 30 }",
//! )?;
//! let declaration = Declaration::new(
//!     &"012".parse()?,
//!     cluster,
//!     [Source {
//!         provider: "google",
//!         account: "012",
//!         default: "project = \"belmont-012\"",
//!         files: BTreeMap::new(),
//!     }],
//!     BTreeMap::from([("cloud".parse()?, instance)]),
//! )?;
//! let held = Held::from([((Provider::Google, String::from("012")), Ok(Vec::new()))]);
//! let declared = declaration.declared(&BTreeSet::new())?;
//! let plan = Plan::new(&declared, &Provisions::default(), &held);
//! let [entry] = plan.entries() else { panic!("one resource") };
//! assert_eq!(entry.resource.to_string(), "google/012/instance/belmont-012-cloud");
//! assert!(matches!(entry.change, Change::Create { .. }));
//! assert_eq!(plan.questions().count(), 0);
//! # Ok::<(), Box<dyn std::error::Error>>(())
//! ```

pub mod cloudflare;
mod declaration;
mod error;
pub mod github;
pub mod google;
pub mod google_workspace;
mod http;
mod kind;
mod pass;
mod plan;
mod provider;
mod record;
pub mod resend;

use std::fmt;

use identity::Id;

pub use declaration::{Declaration, Declared, Instance, Source};
pub use error::{Error, Result};
pub use http::Failure;
pub use pass::{Accounts, Answers, Event, Passed, Settle};
pub use plan::{Change, Entry, Held, Listed, Plan, Question};
pub use record::{Action, Kind, Outcome, Provider, Provision, Provisions, Resource, State};

/// The cluster's id as belmont writes it on what it creates: lower-case base32 of its 32 bytes,
/// 52 characters, which a Compute Engine label value holds.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Mark(String);

impl Mark {
    /// The label key of the mark on a Compute Engine instance, image or bucket.
    pub(crate) const LABEL: &'static str = "belmont-cluster";

    /// Returns the mark of the cluster `id`.
    pub(crate) fn new(id: Id<identity::Cluster>) -> Mark {
        Mark(
            data_encoding::BASE32_NOPAD
                .encode(id.as_bytes())
                .to_lowercase(),
        )
    }

    /// Returns the label value.
    pub(crate) fn label(&self) -> &str {
        &self.0
    }
}

impl fmt::Display for Mark {
    /// Writes the description or comment that marks a resource: `belmont <id>`.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "belmont {}", self.0)
    }
}
