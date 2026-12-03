//! Cloudflare on the typed engine: [`Cloudflare`], the provider of the accounts of
//! `accounts/cloudflare/`, and its kinds, [`record`], [`setting`], [`bot_management`] and
//! [`bucket`].
//!
//! A zone's file, `<zone>.toml`, states the zone's settings and bot management; the file named
//! by the Cloudflare account's 32-digit id states its R2 buckets. A zone's DNS records are not
//! in its file: the records the locket's hosts and modules require come with the file as
//! [`File::required`], derived by the caller, who also names the locket whose marked records the
//! zone's client reads. A record whose content waits on another account's object is a
//! [`Derived`].
//!
//! Each kind lists only what the account's file makes the locket's to read: a zone's settings
//! and bot management when its file states them, the records the zone's client reads, and an
//! account's buckets in the jurisdictions its file names.

use std::collections::{BTreeMap, BTreeSet};

use secrecy::SecretString;
use serde::Deserialize;
use serde::Serialize;
use serde_json::Value as Json;

use super::zone::{BotManagement, stated};
use super::{API, Client, Record, r2};
use crate::engine::{Kinds, Provider};
use crate::http::{Call, Failure, Unseen};

pub mod bot_management;
pub mod bucket;
pub mod record;
pub mod setting;

pub use record::Derived;

#[cfg(test)]
mod tests;

/// Cloudflare: a zone's DNS records, settings and bot management, and an account's R2 buckets.
#[derive(Debug, Clone, Copy)]
pub struct Cloudflare;

/// `accounts/cloudflare/<zone>.toml` or `accounts/cloudflare/<account-id>.toml`, with what the
/// caller derives of the locket's declaration.
#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields, rename_all = "kebab-case")]
pub struct File {
    /// Whether the file states `[[records]]`, which a zone's file does not hold.
    #[serde(default, deserialize_with = "stated")]
    records: bool,
    /// A zone's settings, by Cloudflare's id, each with its value.
    #[serde(default)]
    settings: BTreeMap<String, Json>,
    /// A zone's bot management.
    bot_management: Option<BotManagement>,
    /// The account's buckets, by name.
    #[serde(default)]
    buckets: BTreeMap<String, r2::Bucket>,
    /// What the locket's hosts and modules require of the zone.
    #[serde(skip)]
    pub required: Required,
}

/// What the locket requires of a zone, which its file does not state.
#[derive(Debug, Clone, Default)]
pub struct Required {
    /// The id of the locket whose marked records the zone's client reads; records no comment
    /// marks are read whatever it is.
    pub owner: Option<String>,
    /// The records required, each with its mark.
    pub records: Vec<Marked>,
    /// The records whose content waits on another account's object.
    pub derived: Vec<Derived>,
}

/// A record the locket requires, with the mark that makes it the locket's
/// ([`mark`](crate::mark)).
#[derive(Debug, Clone)]
pub struct Marked {
    /// The record.
    pub record: Record,
    /// Its comment.
    pub mark: String,
}

/// What a file states that its account cannot hold, or a record the declaration requires that
/// Cloudflare refuses.
#[derive(Debug, thiserror::Error)]
pub enum Declaration {
    /// The file states what the sort of account it names does not hold.
    #[error("the file of {sort} `{account}` states `{field}`")]
    Misplaced {
        /// The account.
        account: String,
        /// `zone` or `account`.
        sort: &'static str,
        /// What it states.
        field: &'static str,
    },
    /// A bucket's name breaks Cloudflare's grammar of bucket names.
    #[error("invalid bucket `{name}` of `{account}`")]
    Bucket {
        /// The account.
        account: String,
        /// The bucket.
        name: String,
    },
    /// A record is one Cloudflare refuses.
    #[error("invalid record of zone `{zone}`")]
    Record {
        /// The zone.
        zone: String,
        /// Why.
        #[source]
        reason: Reason,
    },
}

/// Why Cloudflare refuses a record.
#[derive(Debug, thiserror::Error)]
#[error("{0}")]
pub struct Reason(pub String);

impl Declaration {
    /// Returns whether the same declaration can be accepted later: never.
    #[must_use]
    pub fn is_transient(&self) -> bool {
        match self {
            Declaration::Misplaced { .. }
            | Declaration::Bucket { .. }
            | Declaration::Record { .. } => false,
        }
    }
}

/// What an account holds.
enum Sort<'a> {
    /// A zone, with its file.
    Zone(&'a File),
    /// The Cloudflare account, with its buckets.
    Account(&'a BTreeMap<String, r2::Bucket>),
}

impl File {
    /// Returns the file as the account `account` holds it, refusing what that sort of account
    /// does not hold.
    fn sort(&self, account: &str) -> Result<Sort<'_>, Declaration> {
        let misplaced = |sort, field| Declaration::Misplaced {
            account: account.to_owned(),
            sort,
            field,
        };
        if r2::Account::names(account) {
            let field = [
                (self.records, "records"),
                (!self.settings.is_empty(), "settings"),
                (self.bot_management.is_some(), "bot-management"),
            ]
            .into_iter()
            .find_map(|(stated, field)| stated.then_some(field));
            return match field {
                Some(field) => Err(misplaced("account", field)),
                None => Ok(Sort::Account(&self.buckets)),
            };
        }
        let field = [
            (self.records, "records"),
            (!self.buckets.is_empty(), "buckets"),
        ]
        .into_iter()
        .find_map(|(stated, field)| stated.then_some(field));
        match field {
            Some(field) => Err(misplaced("zone", field)),
            None => Ok(Sort::Zone(self)),
        }
    }

    /// Returns the file of the zone `account`, none when `account` is the Cloudflare account.
    fn zone(&self, account: &str) -> Result<Option<&File>, Declaration> {
        Ok(match self.sort(account)? {
            Sort::Zone(file) => Some(file),
            Sort::Account(_) => None,
        })
    }

    /// Returns the buckets of the Cloudflare account `account`, none when `account` is a zone.
    fn buckets(&self, account: &str) -> Result<Option<&BTreeMap<String, r2::Bucket>>, Declaration> {
        Ok(match self.sort(account)? {
            Sort::Zone(_) => None,
            Sort::Account(buckets) => Some(buckets),
        })
    }
}

/// What a zone's file makes the locket's to read, besides its records.
#[derive(Debug)]
struct Scope {
    settings: BTreeSet<String>,
    bot_management: bool,
}

/// An account's token opened: a zone's client, or the Cloudflare account's.
#[derive(Debug)]
pub struct Access(Opened);

#[derive(Debug)]
enum Opened {
    Zone { client: Client, scope: Scope },
    Account(r2::Client),
}

impl Access {
    /// Returns the zone's client and what its file makes readable, none for the Cloudflare
    /// account.
    fn zone(&self) -> Option<(&Client, &Scope)> {
        match &self.0 {
            Opened::Zone { client, scope } => Some((client, scope)),
            Opened::Account(_) => None,
        }
    }

    /// Returns the Cloudflare account's client, none for a zone.
    fn account(&self) -> Option<&r2::Client> {
        match &self.0 {
            Opened::Account(client) => Some(client),
            Opened::Zone { .. } => None,
        }
    }
}

/// Returns the API's address.
fn api() -> String {
    #[cfg(test)]
    if let Some(api) = tests::API.with(|api| api.borrow().clone()) {
        return api;
    }
    API.to_owned()
}

impl Provider for Cloudflare {
    const NAME: &'static str = "cloudflare";
    type Account = File;
    type Client = Access;

    /// Opens a zone or the Cloudflare account, named by its 32-digit id.
    fn open(account: &str, file: &File, token: SecretString) -> Call<Access> {
        let api = api();
        Ok(Access(if r2::Account::names(account) {
            let jurisdictions = r2::jurisdictions(file.buckets.values());
            Opened::Account(r2::Client::listing(account, jurisdictions, token, &api))
        } else {
            let client = Client::at(account, token, &api).owned_by(file.required.owner.as_deref());
            let scope = Scope {
                settings: file.settings.keys().cloned().collect(),
                bot_management: file.bot_management.is_some(),
            };
            Opened::Zone { client, scope }
        }))
    }

    fn kinds() -> Kinds<Cloudflare> {
        Kinds::new()
            .with::<record::Kind>()
            .with::<setting::Kind>()
            .with::<bot_management::Kind>()
            .with::<bucket::Kind>()
    }
}

/// Returns a note of the members of a provider's answer locket does not read.
fn unread(unseen: Unseen) -> Vec<String> {
    if unseen.is_empty() {
        return Vec::new();
    }
    let paths: Vec<String> = unseen.into_iter().collect();
    vec![format!("returns unread fields: {}", paths.join(", "))]
}

/// Returns the names of the fields of `held` that differ from `sent`, both serialised as objects.
fn differing(held: &impl Serialize, sent: &impl Serialize) -> Vec<String> {
    let held = serde_json::to_value(held).unwrap_or_default();
    let sent = serde_json::to_value(sent).unwrap_or_default();
    match (held, sent) {
        (Json::Object(held), Json::Object(sent)) => sent
            .into_iter()
            .filter(|(field, value)| held.get(field) != Some(value))
            .map(|(field, _)| field)
            .collect(),
        _ => Vec::new(),
    }
}

/// Returns the failure of a change Cloudflare accepted and kept `fields` of: none when it kept
/// none.
fn kept(fields: &[String]) -> Call<()> {
    if fields.is_empty() {
        Ok(())
    } else {
        Err(Failure::Kept(format!(
            "cloudflare accepted the change and kept {}",
            fields.join(", ")
        )))
    }
}
