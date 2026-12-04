//! Cloudflare on the typed engine: [`Cloudflare`], the provider of the accounts of
//! `accounts/cloudflare/`, and its kinds, [`record`], [`setting`], [`bot_management`] and
//! [`bucket`].
//!
//! Each kind lists only what the account's file makes the locket's to read: a zone's settings
//! and bot management when its file states them, the records the zone's client reads, and an
//! account's buckets in the jurisdictions its file names.

use std::collections::{BTreeMap, BTreeSet};

use provider::{DomainName, RecordType};
use secrecy::SecretString;
use serde::Deserialize;
use serde_json::Value as Json;

use super::zone::BotManagement;
use super::{Client, r2};
use crate::engine::{Kinds, Provider};
use crate::http::{Call, Failure};

pub(crate) mod bot_management;
pub(crate) mod bucket;
pub(crate) mod record;
mod required;
pub(crate) mod setting;

#[cfg(test)]
mod tests;

/// Cloudflare: a zone's DNS records, settings and bot management, and an account's R2 buckets.
#[derive(Debug, Clone, Copy)]
pub(crate) struct Cloudflare;

/// `accounts/cloudflare/<zone>.toml` or `accounts/cloudflare/<account-id>.toml`.
#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields, rename_all = "kebab-case")]
pub(crate) struct File {
    /// How Cloudflare serves the records the locket requires of a zone, by name and type.
    #[serde(default)]
    records: BTreeMap<DomainName, BTreeMap<RecordType, Serving>>,
    /// A zone's settings, by Cloudflare's id, each with its value.
    #[serde(default)]
    settings: BTreeMap<String, Json>,
    /// A zone's bot management.
    bot_management: Option<BotManagement>,
    /// The account's buckets, by name.
    #[serde(default)]
    buckets: BTreeMap<String, r2::Bucket>,
}

/// How Cloudflare serves the records of one type at one name, `[records."<name>".<type>]` of a
/// zone's file: their TTL in seconds, 1 for Cloudflare's automatic, and whether Cloudflare
/// proxies them. What is left out is automatic and unproxied.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Serving {
    /// The TTL in seconds; 1 is Cloudflare's automatic.
    #[serde(default)]
    ttl: Option<u32>,
    /// Whether Cloudflare proxies the name.
    #[serde(default)]
    proxied: Option<bool>,
}

impl Serving {
    /// Returns why Cloudflare refuses records of `type` served so whatever the zone's plan:
    /// `proxied` of a type it does not proxy or with a TTL other than 1, or a TTL out of the
    /// range it takes.
    fn refused(&self, r#type: RecordType) -> Option<&'static str> {
        let proxied = self.proxied == Some(true);
        let ttl = self.ttl.filter(|ttl| *ttl != 1);
        if proxied && !matches!(r#type, RecordType::A | RecordType::Aaaa | RecordType::Cname) {
            Some("proxied")
        } else if (proxied && ttl.is_some()) || ttl.is_some_and(|ttl| !TTL.contains(&ttl)) {
            Some("ttl")
        } else {
            None
        }
    }
}

/// The widest range of TTLs in seconds a record takes besides 1, Cloudflare's automatic: 30 to
/// 86400 on an Enterprise zone, from 60 on any other, whose plan locket does not read.
const TTL: std::ops::RangeInclusive<u32> = 30..=86_400;

/// What a file states that its account cannot hold.
#[derive(Debug, thiserror::Error)]
pub(crate) enum Declaration {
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
    /// A record's serving is one Cloudflare refuses: `proxied` of a type other than A, AAAA
    /// and CNAME, a TTL other than 1 of a proxied record, or a TTL outside 30 to 86400.
    #[error("invalid `{field}` of records `{name} {type}` of zone `{account}`")]
    Serving {
        /// The zone.
        account: String,
        /// The records' name.
        name: DomainName,
        /// Their type.
        r#type: RecordType,
        /// The field Cloudflare refuses.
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
        if r2::names(account) {
            let field = [
                (!self.records.is_empty(), "records"),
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
        if !self.buckets.is_empty() {
            return Err(misplaced("zone", "buckets"));
        }
        for (name, types) in &self.records {
            for (r#type, serving) in types {
                if let Some(field) = serving.refused(*r#type) {
                    return Err(Declaration::Serving {
                        account: account.to_owned(),
                        name: name.clone(),
                        r#type: *r#type,
                        field,
                    });
                }
            }
        }
        Ok(Sort::Zone(self))
    }

    /// Returns how Cloudflare serves the zone's records of `type` at `name`, as records are
    /// compared: automatic and unproxied where the file states none.
    pub(super) fn serving(&self, r#type: &str, name: &str) -> (u32, bool) {
        let serving = (self.records.iter())
            .find(|(stated, _)| super::normal(stated.as_str()) == name)
            .and_then(|(_, types)| {
                types
                    .iter()
                    .find(|(stated, _)| stated.to_string() == r#type)
            })
            .map(|(_, serving)| *serving)
            .unwrap_or_default();
        (serving.ttl.unwrap_or(1), serving.proxied.unwrap_or(false))
    }

    /// Returns each `[records."<name>".<type>]` of the file, as records are compared.
    pub(super) fn served(&self) -> impl Iterator<Item = (String, String)> + '_ {
        (self.records.iter()).flat_map(|(name, types)| {
            (types.keys()).map(move |r#type| (r#type.to_string(), super::normal(name.as_str())))
        })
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
pub(crate) struct Access(Opened);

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

    /// Returns the zone's client, refused for the Cloudflare account.
    fn client(&self) -> Call<&Client> {
        let refused = || Failure::Refused(String::from("the Cloudflare account holds no zone"));
        self.zone().map(|(client, _)| client).ok_or_else(refused)
    }

    /// Returns the Cloudflare account's client, none for a zone.
    fn account(&self) -> Option<&r2::Client> {
        match &self.0 {
            Opened::Account(client) => Some(client),
            Opened::Zone { .. } => None,
        }
    }
}

impl Access {
    /// Returns the access of `account`, a zone or the Cloudflare account named by its 32-digit
    /// id, whose file is `file`, with `token`, against the API at `api`: a zone's client reads
    /// the records `owner`, a locket's id, marks, and the records no comment marks.
    #[must_use]
    pub(crate) fn new(
        account: &str,
        file: &File,
        token: SecretString,
        api: &str,
        owner: Option<&str>,
    ) -> Access {
        Access(if r2::names(account) {
            let jurisdictions = r2::jurisdictions(file.buckets.values());
            Opened::Account(r2::Client::listing(account, jurisdictions, token, api))
        } else {
            let client = Client::at(account, token, api).owned_by(owner);
            let scope = Scope {
                settings: file.settings.keys().cloned().collect(),
                bot_management: file.bot_management.is_some(),
            };
            Opened::Zone { client, scope }
        })
    }
}

impl Provider for Cloudflare {
    const NAME: &'static str = "cloudflare";
    type Account = File;
    type Client<'a> = Access;

    fn kinds() -> Kinds<Cloudflare> {
        Kinds::new()
            .with::<record::Kind>()
            .with::<setting::Kind>()
            .with::<bot_management::Kind>()
            .with::<bucket::Kind>()
    }
}
