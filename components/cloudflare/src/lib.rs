//! `cloudflare`: publishes names and makes buckets in a Cloudflare account.
//!
//! It is granted `http` to `api.cloudflare.com`, and reads through `wasi:config` its settings
//! `token`, an API token with Zone Read and DNS Write on each zone the locket names, and Workers
//! R2 Storage Write where it makes buckets; and `account`, the account's id, where it makes
//! buckets.
//!
//! A DNS record is in the zone of the longest name that ends its name, of the zones the token
//! reaches; its TTL is automatic and Cloudflare does not proxy it. A record the provider makes
//! carries the locket's [mark](provider::mark) as its comment, and the records that carry it are
//! the ones a plan holds.
//!
//! A bucket is an R2 bucket. Its settings are its `jurisdiction`, `default` where none is
//! stated; its `location`, the region it is made in, which Cloudflare chooses where none is
//! stated; and the `storage-class` of the objects uploaded to it, `Standard` where none is
//! stated. Its jurisdiction and location are fixed when it is made. An R2 bucket carries no
//! mark, so a plan holds the account's buckets of the names stated and deletes none.

use std::cell::RefCell;
use std::collections::BTreeMap;

use locket::Principal;
use locket::bucket::Bucket;
use locket::dns::Record;
use locket::provider::{Change, Outcome, Request, Response};
use provider::{Account, Failure};

use crate::client::Client;
use crate::wire::{DnsRecord, NewBucket, Zone};

mod client;
mod dns;
mod r2;
mod wire;

locket::component! {
    "locket:dns/handler" => records,
    "locket:bucket/handler" => buckets,
}

/// The setting that holds the API token.
const TOKEN: &str = "token";

/// The setting that holds the account's id.
const ACCOUNT: &str = "account";

/// Handles a request of `locket:dns`.
async fn records(_principal: Principal, request: Request<Record>) -> locket::Result<Response<Record>> {
    provider::handle(&Cloudflare::new()?, request).await
}

/// Handles a request of `locket:bucket`.
async fn buckets(_principal: Principal, request: Request<Bucket>) -> locket::Result<Response<Bucket>> {
    provider::handle(&Cloudflare::new()?, request).await
}

/// The account, for one request: its client, the locket's mark, and what the request has read
/// of its zones.
struct Cloudflare {
    client: Client,
    mark: String,
    zones: RefCell<Option<Vec<Zone>>>,
    /// The records of each zone read, by the zone's id, less those a change has taken.
    records: RefCell<BTreeMap<String, Vec<DnsRecord>>>,
}

impl Cloudflare {
    /// Returns the account its settings name.
    fn new() -> locket::Result<Cloudflare> {
        Ok(Cloudflare {
            client: Client::new(provider::setting(TOKEN)?),
            mark: provider::mark(&provider::setting(locket::setting::LOCKET)?),
            zones: RefCell::default(),
            records: RefCell::default(),
        })
    }

    /// Returns the zones the token reaches, read once.
    async fn zones(&self) -> Result<Vec<Zone>, Failure> {
        if let Some(zones) = self.zones.borrow().clone() {
            return Ok(zones);
        }
        let zones = self.client.zones().await?;
        *self.zones.borrow_mut() = Some(zones.clone());
        Ok(zones)
    }

    /// Returns the zone that holds `name`.
    async fn zone(&self, name: &str) -> Result<Zone, Failure> {
        let zones = self.zones().await?;
        dns::zone(&zones, name)
            .cloned()
            .ok_or_else(|| Failure::Refused(format!("no zone of the account holds `{name}`")))
    }

    /// Takes the id of the locket's record `record` in `zone`, which the zone's records read once
    /// hold, or `None` where they hold none.
    async fn take(&self, zone: &Zone, record: &Record) -> Result<Option<String>, Failure> {
        if !self.records.borrow().contains_key(&zone.id) {
            let records = self.client.records(&zone.id).await?;
            self.records.borrow_mut().insert(zone.id.clone(), records);
        }
        let mut records = self.records.borrow_mut();
        let records = records.entry(zone.id.clone()).or_default();
        let found = records.iter().position(|held| {
            held.comment.as_deref() == Some(self.mark.as_str()) && dns::held(held).as_ref() == Some(record)
        });
        Ok(found.map(|found| records.remove(found).id))
    }
}

/// Returns the outcome of a record Cloudflare answers it holds.
fn made(record: &DnsRecord) -> Result<Outcome<Record>, Failure> {
    dns::held(record)
        .map(Outcome::Made)
        .ok_or_else(|| Failure::Refused(format!("unreadable record `{}` answered", record.name)))
}

/// Returns the error of a record the account no longer holds.
fn unheld(record: &Record) -> Failure {
    let kind = dns::name(record.kind);
    Failure::Refused(format!("record `{} {kind} {}` is no longer held", record.name, record.value))
}

impl Account<Record> for Cloudflare {
    async fn plan(&self, stated: Vec<Record>) -> Result<Vec<Change<Record>>, Failure> {
        let zones = self.zones().await?;
        let mut held = Vec::new();
        for zone in &zones {
            held.extend(dns::marked(&self.client.records(&zone.id).await?, &self.mark));
        }
        dns::plan(&stated, &zones, held)
    }

    async fn apply(&self, change: Change<Record>) -> Result<Outcome<Record>, Failure> {
        match change {
            Change::Create(record) => {
                let record = dns::canonical(&record)?;
                let zone = self.zone(&record.name).await?;
                let write = dns::write(&record, &self.mark)?;
                made(&self.client.create_record(&zone.id, &write).await?)
            }
            Change::Update { from, to } => {
                let (from, to) = (dns::canonical(&from)?, dns::canonical(&to)?);
                let zone = self.zone(&from.name).await?;
                let id = self.take(&zone, &from).await?.ok_or_else(|| unheld(&from))?;
                let write = dns::write(&to, &self.mark)?;
                made(&self.client.change_record(&zone.id, &id, &write).await?)
            }
            Change::Delete(record) => {
                let record = dns::canonical(&record)?;
                let zone = self.zone(&record.name).await?;
                if let Some(id) = self.take(&zone, &record).await? {
                    self.client.delete_record(&zone.id, &id).await?;
                }
                Ok(Outcome::Deleted)
            }
        }
    }
}

/// Returns the account's id.
fn account() -> Result<String, Failure> {
    Ok(provider::setting(ACCOUNT)?)
}

impl Account<Bucket> for Cloudflare {
    async fn plan(&self, stated: Vec<Bucket>) -> Result<Vec<Change<Bucket>>, Failure> {
        let stated = stated.iter().map(r2::stated).collect::<Result<Vec<_>, _>>()?;
        let account = account()?;
        let mut held = Vec::new();
        for jurisdiction in r2::jurisdictions(&stated) {
            let buckets = self.client.buckets(&account, &jurisdiction).await?;
            held.extend(buckets.iter().map(|bucket| r2::held(bucket, &jurisdiction)));
        }
        Ok(r2::plan(stated, held))
    }

    async fn apply(&self, change: Change<Bucket>) -> Result<Outcome<Bucket>, Failure> {
        let account = account()?;
        match change {
            Change::Create(bucket) => {
                let bucket = r2::stated(&bucket)?;
                let jurisdiction = &bucket.settings[r2::JURISDICTION];
                let new = NewBucket {
                    name: &bucket.name,
                    location_hint: bucket.settings.get(r2::LOCATION).map(String::as_str),
                    storage_class: &bucket.settings[r2::STORAGE_CLASS],
                };
                let made = self.client.create_bucket(&account, jurisdiction, &new).await?;
                Ok(Outcome::Made(r2::held(&made, jurisdiction)))
            }
            Change::Update { from, to } => {
                let to = r2::stated(&to)?;
                if r2::fixed(&from, &to) {
                    return Err(Failure::Refused(format!(
                        "bucket `{}` keeps the jurisdiction and location it was made with",
                        to.name
                    )));
                }
                let jurisdiction = &to.settings[r2::JURISDICTION];
                let class = &to.settings[r2::STORAGE_CLASS];
                self.client.set_storage_class(&account, jurisdiction, &to.name, class).await?;
                let mut settings = from.settings;
                settings.insert(r2::STORAGE_CLASS.into(), class.clone());
                Ok(Outcome::Made(Bucket { name: to.name, settings }))
            }
            Change::Delete(bucket) => Err(Failure::Refused(format!(
                "bucket `{}` carries no mark of the locket that made it",
                bucket.name
            ))),
        }
    }
}
