//! provision: the owner's services, declared in `accounts/`, compared with what each account
//! holds, and changed to agree, by `locket deploy`. locket keeps no record of them.
//!
//! A provider is the company whose API holds an account; an account is the owner's zone,
//! Cloudflare account, organisation, team or project there. A provider's accounts are the files
//! `accounts/<provider>/<account>.toml`, at the declaration's root, beside the provider's one
//! sealed token, `token.secret`. An account's file holds its settings and its objects: a
//! Cloudflare zone's settings and bot management, and a Cloudflare account's R2 buckets
//! ([`cloudflare`]); a GitHub owner's settings, members and shared repository settings, and its
//! repositories with their deploy keys ([`github`]); a Resend team's sending domains
//! ([`resend`]). A Google Cloud project's file states its number and at most its billing
//! export, which `locket cost` reads ([`google_cloud::cost`]): the locket's hosts declare its
//! objects, an instance per cloud host with its network, address, firewall rule and snapshot
//! schedule, and each bucket a host writes to with its provider in the locket's pool, each marked
//! the locket's, so a project holds several lockets ([`google_cloud`]).
//!
//! [`open`] reads each file as its provider's grammar and opens the provider's client with its
//! token, which `declaration` opens under the root seed, into [`Accounts`], with the [`Locket`]
//! whose hosts declare objects, and the source of the cloud hosts' images ([`Images`]). Each
//! provider is an [`engine::Provider`] and each sort of object it holds an [`engine::Kind`]:
//! [`observe`] reads what each account holds, [`plan`] decides each object's [`Change`], and
//! [`apply`] makes the changes still as planned ([`engine`]). An account is held to its
//! declaration: an object held and not declared is deleted, retired or kept as its kind says.
//! A kind whose list fails fails with the kinds after it, and the rest of its account plans.
//! An object is keyed by what the declaration states of it, so planning again after a failed or
//! interrupted apply finds what the apply made. A deletion is seen in `diff` before `deploy`
//! makes it.
//!
//! # DNS records
//!
//! A zone's records are stated by what uses each name, never in the zone's file: a NixOS host's
//! modules state the names it answers to, `locket.names`, each an address record of the host's
//! public address, and the records it needs, `locket.dns`; and the ports `networking.firewall`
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
//! Each domain a Resend team's file lists requires the records Resend states of it, read from
//! Resend. A declared SPF record that permits Resend to send for a domain no Resend account
//! lists is noted by `diff`.
//!
//! A zone's file holds its settings and bot management alone, and one that states `[[records]]`
//! is refused. Each record is marked as its locket's by its comment, `locket <id> <host>` of a
//! host's and `locket <id>` of the locket's own and of Resend's ([`marked`]), and `diff` names the
//! host it comes from, or `the locket`. A zone is held to what its locket states: a record
//! nothing states is deleted, and a record another locket of a chain marks is left to it. A
//! name belongs to one host and a record to one source: two that claim one, or one name's
//! CNAME, are refused, naming both. A stated record the zone holds unmarked is marked by an
//! update. A record whose value waits on another object, a cloud host's address or a Resend
//! domain, is [`Change::Pending`], made once the apply has made that object. When a host or the
//! locket's modules fail to evaluate, no zone and no Google Cloud project is read.

pub mod cloudflare;
pub mod engine;
pub mod github;
mod google;
pub mod google_cloud;
mod http;
mod locket;
mod mark;
mod open;
pub mod resend;

pub use engine::{
    Accounts, Address, Change, Difference, Entry, Error, Note, Outcome, Plan, apply, observe, plan,
    render, text,
};
pub use google_cloud::{BootImage, Images};
pub use http::Failure;
pub use locket::{Host, Locket};
pub use mark::marked;
pub use open::open;
