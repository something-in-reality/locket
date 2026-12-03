//! provision: the owner's services, declared in `accounts/`, compared with what each account
//! holds, and changed to agree, by `locket deploy`. locket keeps no record of them.
//!
//! A provider is the company whose API holds an account; an account is the owner's zone,
//! Cloudflare account, organisation, domain or project there. A provider's accounts are the files
//! `accounts/<provider>/<account>.toml`, at the declaration's root, beside the provider's one
//! sealed token, `token.secret`. An account's file holds its settings and its resources: a
//! Cloudflare zone's settings and bot management; a Cloudflare account's R2 buckets; a forge's
//! owner's settings, members and shared repository settings, and its repositories with their
//! deploy keys ([`forge`], whose one forge is GitHub). A host states each Resend domain it sends
//! from. A Google Cloud project is named by the locket and declares nothing of its own: the
//! locket's cloud hosts declare its resources ([`Declared::with_hosts`]), an instance per host
//! with its network, address and firewall rule, each marked the locket's, so a project holds
//! several lockets. A project's file may name its billing account's cost export, which
//! [`Declared::cost`] reads.
//!
//! [`Declared`] holds the accounts and the resources they declare. [`Declared::open`] takes
//! each provider's token, which `declaration` opens under the root seed, into [`Accounts`], with
//! the source of the cloud hosts' images and credential volumes ([`Images`]).
//! [`Accounts::plan`] reads what each account holds and decides, as [`Plan::new`], each
//! resource's [`Change`]: declared and agreeing, nothing; differing, an update or, for a field
//! only a new object takes, a replacement; declared and not held, a creation; held, not declared
//! and of a kind the provider creates on request, a removal: an account is held to its
//! declaration; a name two held objects share, failed. A field a kind defaults is declared where
//! the declaration leaves it out. A resource is identified by its kind and name, so planning again
//! after a failed or interrupted pass finds what the pass made. The plan's notes hold what a
//! provider says of an account or a resource, what the providers' answers hold that locket does
//! not read, and a creation that may be a rename of a resource removed. A resource whose own read
//! fails is failed, and the rest of its account is planned. [`Accounts::pass_with`] plans again,
//! then makes each account's changes that are still the ones shown, as steps in one order, an
//! account stopping at its first change that fails. Each kind states its rules once, and each
//! provider implements one interface, so a provider is a module of this crate. A removal is seen
//! in `diff` before `deploy` makes it.
//!
//! # DNS records
//!
//! A zone's records are stated by what uses each name, never in the zone's file: a NixOS host's
//! modules state the names it answers to, `locket.names`, each an address record of the host's
//! public address, and the records it needs, `locket.dns`; a Resend domain a host sends from,
//! `locket.resend`, derives the records Resend requires; and the ports `networking.firewall`
//! opens are its cloud host's firewall rule. Listing the module on a host adds these, and
//! removing it removes them:
//!
//! ```nix
//! # modules/mail/stalwart/default.nix
//! {
//!   nixos = {
//!     networking.firewall.allowedTCPPorts = [ 25 465 ];
//!     locket.names = [ "mail.example.com" ];
//!     locket.dns."example.com" = [
//!       { type = "MX"; content = "mail.example.com"; priority = 10; }
//!       { type = "TXT"; name = "mail._domainkey"; dkim = "dkim"; }
//!     ];
//!     locket.resend."example.com" = { region = "eu-west-1"; key = "resend-key"; };
//!   };
//! }
//! ```
//!
//! A record that uses no host's name, such as a placeholder address, is stated in the
//! `locket.dns` of a module `[locket] modules` lists, in its part's `locket` module:
//!
//! ```nix
//! # modules/zones/placeholder.nix
//! {
//!   locket.dns."example.com" = [ { type = "AAAA"; content = "100::"; proxied = true; } ];
//! }
//! ```
//!
//! A zone's file holds its settings and bot management alone, and one that states `[[records]]`
//! is refused. Each record is marked as its locket's by its comment, `locket <id> <host>` of a
//! host's and `locket <id>` of the locket's own ([`Declared::with_requirements`]), and `diff`
//! names the host it comes from, or `the locket`. A zone is held to what its locket states: a
//! record nothing states is removed, and a record another locket of a chain marks is left to it.
//! A name belongs to one host and a record to one source: two that claim one, or one name's
//! CNAME, are refused, naming both. A stated record the zone holds unmarked is marked by an
//! update. A record whose value waits on another resource of the pass, a cloud host's address or
//! a Resend domain's records, is [`Change::Pending`], made once the pass has made that resource.
//!
//! A Resend domain is stored nowhere but in the systems that state it: each host's system in the
//! newest `Declaration` holds its domains with their keys rekeyed for it, and a domain no host
//! states any longer is removed with the key of the system that stated it. When a host or the
//! locket's modules fail to evaluate, no zone and no Resend domain is read
//! ([`Declared::unevaluated`]).
//!
//! # Examples
//!
//! The plan of a declared repository against an owner that holds another:
//!
//! ```
//! use std::collections::BTreeMap;
//!
//! use provision::forge::{self, Forge};
//! use provision::{Change, Declared, Held, Kind, Listed, Plan, Provider, Source};
//!
//! let declaration = Declared::new([Source {
//!     provider: "github",
//!     account: "012-dev",
//!     text: "[repositories.website]\ndescription = \"012.dev\"",
//! }])?;
//! let old = Listed {
//!     kind: Kind::Forge(forge::Kind::Repository { name: "old".into() }),
//!     id: "7".into(),
//!     fields: BTreeMap::new(),
//! };
//! let accounts = BTreeMap::from([(String::from("012-dev"), Ok(vec![old].into()))]);
//! let held = Held::from([(Provider::Forge(Forge::Github), Ok(accounts))]);
//! let plan = Plan::new(declaration.resources(), &held);
//! let lines: Vec<String> = plan
//!     .entries()
//!     .iter()
//!     .map(|entry| format!("{} {}", entry.resource, entry.word()))
//!     .collect();
//! assert_eq!(
//!     lines,
//!     ["github/012-dev/repository/website new", "github/012-dev/repository/old removed"]
//! );
//! assert!(matches!(plan.entries()[0].change, Change::Create(_)));
//! assert_eq!(plan.entries()[1].detail(), "archive");
//! # Ok::<(), Box<dyn std::error::Error>>(())
//! ```

pub mod cloudflare;
mod declared;
pub mod dns;
mod error;
#[cfg(test)]
mod fixtures;
pub mod forge;
mod github;
mod google;
pub mod google_cloud;
mod http;
mod kind;
mod mark;
mod pass;
mod plan;
mod provider;
mod requirements;
pub mod resend;
mod resource;

pub use declared::{ACCOUNTS, Declared, Source};
pub use error::{Error, Result};
pub use google_cloud::{BootImage, Images};
pub use http::Failure;
pub use pass::{Accounts, Outcome};
pub use plan::{
    Change, Difference, Entry, Held, Listed, Listing, Note, Origin, Plan, Subject, text,
};
pub use requirements::{Keys, Requirements};
pub use resource::{Kind, Provider, Resource};
