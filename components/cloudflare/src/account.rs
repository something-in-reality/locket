//! The Cloudflare account, as one request reaches it: its zones and their records, read once.

use std::cell::RefCell;
use std::collections::BTreeMap;

use locket::schema::identity::{Id, Locket};
use locket::schema::provider::dns::{Change, Outcome, Record, Update};
use locket::schema::{Error, Result};
use provider::Account;

use crate::client::Client;
use crate::dns;
use crate::wire::{DnsRecord, Zone};

/// The account, for one request: its client, the locket's id, and what the request has read of
/// its zones.
#[derive(Debug)]
pub(crate) struct Cloudflare {
    client: Client,
    locket: Id<Locket>,
    zones: RefCell<Option<Vec<Zone>>>,
    /// The records of each zone read, by the zone's id, less those a change has taken.
    records: RefCell<BTreeMap<String, Vec<DnsRecord>>>,
}

impl Cloudflare {
    /// Returns the account the API token `token` reaches, for the locket `locket`.
    pub(crate) fn new(token: String, locket: Id<Locket>) -> Cloudflare {
        Cloudflare {
            client: Client::new(token),
            locket,
            zones: RefCell::default(),
            records: RefCell::default(),
        }
    }

    /// Returns the zones the token reaches, read once.
    async fn zones(&self) -> Result<Vec<Zone>> {
        if let Some(zones) = self.zones.borrow().clone() {
            return Ok(zones);
        }
        let zones = self.client.zones().await?;
        *self.zones.borrow_mut() = Some(zones.clone());
        Ok(zones)
    }

    /// Returns the zone that holds `name`.
    async fn zone(&self, name: &str) -> Result<Zone> {
        Ok(dns::zone(&self.zones().await?, name)?.clone())
    }

    /// Takes the id of the locket's record `record` in `zone`, which the zone's records read once
    /// hold, or `None` where they hold none.
    async fn take(&self, zone: &Zone, record: &Record) -> Result<Option<String>> {
        if !self.records.borrow().contains_key(&zone.id) {
            let records = self.client.records(&zone.id).await?;
            self.records.borrow_mut().insert(zone.id.clone(), records);
        }
        let mut records = self.records.borrow_mut();
        let records = records.entry(zone.id.clone()).or_default();
        let found = records
            .iter()
            .position(|held| dns::is(held, record, &self.locket));
        Ok(found.map(|found| records.remove(found).id))
    }
}

/// Returns the outcome of a record Cloudflare answers it holds.
fn made(record: &DnsRecord) -> Result<Outcome> {
    dns::held(record)
        .map(Outcome::Made)
        .ok_or_else(|| Error::Reject(format!("unreadable record `{}` answered", record.name)))
}

impl Account<Record> for Cloudflare {
    async fn plan(&self, stated: Vec<Record>) -> Result<Vec<Change>> {
        let zones = self.zones().await?;
        let mut records = Vec::new();
        for zone in &zones {
            records.extend(self.client.records(&zone.id).await?);
        }
        dns::plan(&stated, &zones, &records, &self.locket)
    }

    async fn apply(&self, change: Change) -> Result<Outcome> {
        match change {
            Change::Create(record) => {
                let record = dns::canonical(&record)?;
                let zone = self.zone(&record.name).await?;
                let write = dns::write(&record, &provider::mark(&self.locket))?;
                made(&self.client.create_record(&zone.id, &write).await?)
            }
            Change::Update(Update { from, to }) => {
                let (from, to) = (dns::canonical(&from)?, dns::canonical(&to)?);
                let zone = self.zone(&from.name).await?;
                let id = self.take(&zone, &from).await?.ok_or_else(|| {
                    Error::Reject(format!("record `{from}` is not held as the locket's"))
                })?;
                let write = dns::write(&to, &provider::mark(&self.locket))?;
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
