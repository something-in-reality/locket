//! A zone as an account, accessed for the duration of one request: its DNS records
//! ([`Records`]), and the settings and bot management configured by its settings ([`Things`]).

use std::cell::RefCell;

use infrastructure::account::{read, resource, state};
use infrastructure::{Held, Kind};
use locket::schema::identity::{Id, Locket};
use locket::schema::provider::Resource;
use locket::schema::provider::dns::Record;
use locket::schema::{Error, Result};
use serde_json::Value;

use crate::account::{self, BOT_MANAGEMENT, SETTING};
use crate::client::Client;
use crate::dns;
use crate::wire::{DnsRecord, Setting};

/// A zone for the duration of one request: the client, the zone's name, the locket's id, the
/// zone's id (looked up once), and the records read by a plan.
#[derive(Debug)]
pub(crate) struct Zone {
    client: Client,
    name: String,
    locket: Id<Locket>,
    id: RefCell<Option<String>>,
    /// The records read, minus those already taken by a change.
    records: RefCell<Vec<DnsRecord>>,
}

impl Zone {
    /// Creates the zone `name`, accessed with the API token `token`, for the locket `locket`.
    pub(crate) fn new(token: String, name: &str, locket: Id<Locket>) -> Zone {
        Zone {
            client: Client::new(token),
            name: name.trim_end_matches('.').to_ascii_lowercase(),
            locket,
            id: RefCell::default(),
            records: RefCell::default(),
        }
    }

    /// Returns the zone's name, in lower case and without a trailing dot.
    pub(crate) fn name(&self) -> &str {
        &self.name
    }

    /// Returns the zone's id, looked up once.
    async fn id(&self) -> Result<String> {
        if let Some(id) = self.id.borrow().clone() {
            return Ok(id);
        }
        let id = self.client.zone(&self.name).await?.id;
        *self.id.borrow_mut() = Some(id.clone());
        Ok(id)
    }

    /// Removes the locket's record `record` from the records read, and returns its id.
    fn take(&self, record: &Record) -> Result<String> {
        let mut records = self.records.borrow_mut();
        let found = records
            .iter()
            .position(|held| dns::is(held, record, &self.locket));
        let found = found.ok_or_else(|| {
            Error::Reject(format!("record `{record}` is not owned by this locket"))
        })?;
        Ok(records.remove(found).id)
    }

    /// Returns the zone's value of each setting in `stated`. Settings missing from the zone's
    /// list of settings are read individually by id.
    async fn settings(&self, id: &str, stated: &[Resource]) -> Result<Vec<Setting>> {
        let wanted: Vec<&str> = (stated.iter())
            .filter(|thing| thing.kind == SETTING)
            .map(|thing| thing.name.as_str())
            .collect();
        if wanted.is_empty() {
            return Ok(Vec::new());
        }
        let mut settings = self.client.settings(id).await?;
        for name in wanted {
            if settings.iter().all(|setting| setting.id != name) {
                settings.extend(self.client.setting(id, name).await?);
            }
        }
        Ok(settings)
    }

    /// Sets the thing `to`, whose current value is `from` if it exists, and returns it as
    /// Cloudflare stores it afterwards.
    async fn set(&self, from: Option<&Resource>, to: &Resource) -> Result<Resource> {
        let id = self.id().await?;
        let stated = state(to)?;
        let value = match to.kind.as_str() {
            SETTING => {
                let set = self.client.set_setting(&id, &to.name, &stated).await?;
                set.value.unwrap_or(Value::Null)
            }
            BOT_MANAGEMENT => {
                let held = account::bot_management(self.client.bot_management(&id).await?);
                let from = from.map(state).transpose()?;
                let from = from.unwrap_or_else(|| Value::Object(serde_json::Map::new()));
                let fields = account::put(&held, &from, &stated);
                let put = self.client.put_bot_management(&id, &fields).await?;
                account::bot_management(put)
            }
            _ => {
                return Err(Error::Reject(format!(
                    "zone `{}` has no {} `{}`",
                    self.name, to.kind, to.name
                )));
            }
        };
        Ok(resource(&to.kind, &to.name, &value))
    }
}

/// The zone's DNS records. A record belongs to the locket if its comment is the locket's owner
/// text.
#[derive(Debug, Clone, Copy)]
pub(crate) struct Records;

impl Kind for Records {
    type Account = Zone;
    type Resource = Record;
    type Content = ();

    fn resource(record: &Record) -> Resource {
        dns::resource(record)
    }

    async fn list(zone: &Zone, stated: &[Record]) -> Result<Vec<Held<Record>>> {
        if let Some(record) = stated
            .iter()
            .find(|record| !dns::within(&zone.name, &record.name))
        {
            return Err(Error::Reject(format!(
                "zone `{}` has no `{}`",
                zone.name, record.name
            )));
        }
        let records = zone.client.records(&zone.id().await?).await?;
        let held = records.iter().filter_map(|record| {
            Some(Held {
                thing: dns::held(record)?,
                owned: dns::owned(record, &zone.locket),
            })
        });
        let held = held.collect();
        *zone.records.borrow_mut() = records;
        Ok(held)
    }

    async fn create(zone: &Zone, record: &Record, (): ()) -> Result<Record> {
        let write = dns::write(record, &infrastructure::owner(&zone.locket))?;
        made(&zone.client.create_record(&zone.id().await?, &write).await?)
    }

    async fn update(zone: &Zone, from: &Record, to: &Record) -> Result<Record> {
        let id = zone.take(from)?;
        let write = dns::write(to, &infrastructure::owner(&zone.locket))?;
        made(
            &zone
                .client
                .change_record(&zone.id().await?, &id, &write)
                .await?,
        )
    }

    async fn delete(zone: &Zone, record: &Record) -> Result<()> {
        let id = zone.take(record)?;
        zone.client.delete_record(&zone.id().await?, &id).await
    }
}

/// Returns the record that Cloudflare's response reports as stored.
fn made(record: &DnsRecord) -> Result<Record> {
    dns::held(record).ok_or_else(|| {
        Error::Reject(format!(
            "failed to read record `{}` in the response",
            record.name
        ))
    })
}

/// The things a zone's settings configure: each setting and the bot management. Each exists as
/// long as the zone does, is read only if configured, and is never deleted.
#[derive(Debug, Clone, Copy)]
pub(crate) struct Things;

impl Kind for Things {
    type Account = Zone;
    type Resource = Resource;
    type Content = ();

    fn resource(thing: &Resource) -> Resource {
        thing.clone()
    }

    fn as_stated(held: &Resource, stated: &Resource) -> Resource {
        read(held, stated)
    }

    async fn list(zone: &Zone, stated: &[Resource]) -> Result<Vec<Held<Resource>>> {
        let id = zone.id().await?;
        let settings = zone.settings(&id, stated).await?;
        let bot = if stated.iter().any(|thing| thing.kind == BOT_MANAGEMENT) {
            Some(account::bot_management(
                zone.client.bot_management(&id).await?,
            ))
        } else {
            None
        };
        let held = stated.iter().filter_map(|thing| {
            let value = match thing.kind.as_str() {
                SETTING => settings
                    .iter()
                    .find(|setting| setting.id == thing.name)
                    .map(|setting| setting.value.clone().unwrap_or(Value::Null)),
                _ => bot.clone(),
            }?;
            Some(Held::owned(resource(&thing.kind, &thing.name, &value)))
        });
        Ok(held.collect())
    }

    async fn create(zone: &Zone, thing: &Resource, (): ()) -> Result<Resource> {
        zone.set(None, thing).await
    }

    async fn update(zone: &Zone, from: &Resource, to: &Resource) -> Result<Resource> {
        zone.set(Some(from), to).await
    }

    async fn delete(_: &Zone, thing: &Resource) -> Result<()> {
        Err(Error::Reject(format!(
            "{} `{}` belongs to the zone and cannot be deleted",
            thing.kind, thing.name
        )))
    }
}
