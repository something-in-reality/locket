//! A zone as an account, accessed for the duration of one request: its DNS records
//! ([`Records`]), and the settings and bot management configured by its settings ([`Things`]).

use std::cell::RefCell;

use infrastructure::Found;
use infrastructure::account::Thing;
use locket::schema::Result;
use locket::schema::identity::{Id, Locket};
use locket::schema::provider::Resource;
use locket::schema::provider::dns::Record;
use serde_json::{Map, Value};

use crate::account::{self, Kind};
use crate::client::Client;
use crate::dns;
use crate::error::Error;
use crate::wire::{DnsRecord, Setting};

/// A zone for the duration of one request: the client, the zone's name, the locket's id, and the
/// zone's id (looked up once).
#[derive(Debug)]
pub(crate) struct Zone {
    client: Client,
    name: String,
    locket: Id<Locket>,
    id: RefCell<Option<String>>,
}

impl Zone {
    /// Creates the zone `name`, accessed with the API token `token`, for the locket `locket`.
    pub(crate) fn new(token: String, name: &str, locket: Id<Locket>) -> Zone {
        Zone {
            client: Client::new(token),
            name: name.trim_end_matches('.').to_ascii_lowercase(),
            locket,
            id: RefCell::default(),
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

    /// Returns the id of the locket's record `record` among `records`, the records a plan read.
    ///
    /// # Panics
    ///
    /// Panics if `records` contain no record equal to `record` that the locket owns. A plan's
    /// change names only a record its listing read.
    fn id_of(&self, records: &[DnsRecord], record: &Record) -> String {
        let found = records
            .iter()
            .find(|stored| dns::is(stored, record, &self.locket));
        let found = found.expect("a plan's change names a record the listing read");
        found.id.clone()
    }

    /// Returns the zone's value of each setting in `configured`. Settings missing from the zone's
    /// list of settings are read individually by id.
    async fn settings(&self, id: &str, configured: &[Thing<Kind>]) -> Result<Vec<Setting>> {
        let wanted: Vec<&str> = (configured.iter())
            .filter(|thing| thing.kind == Kind::Setting)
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

    /// Sets the thing `to`, whose current state is `from` if it exists.
    async fn set(&self, from: Option<&Thing<Kind>>, to: &Thing<Kind>) -> Result<()> {
        let id = self.id().await?;
        match to.kind {
            Kind::Setting => self.client.set_setting(&id, &to.name, &to.state).await,
            Kind::BotManagement => {
                let current = account::bot_management(self.client.bot_management(&id).await?);
                let none = Value::Object(Map::new());
                let from = from.map_or(&none, |from| &from.state);
                let fields = account::put(&current, from, &to.state);
                self.client.put_bot_management(&id, &fields).await
            }
        }
    }
}

/// The zone's DNS records. A record belongs to the locket if its comment is the locket's owner
/// text.
#[derive(Debug, Clone, Copy)]
pub(crate) struct Records;

impl infrastructure::Kind for Records {
    /// The records of one name and type are one for each value: the `A` record of a hostname for
    /// each edge, or the `TXT` records of a domain.
    const SHARED_NAMES: bool = true;

    type Account = Zone;
    type Configured = Record;
    type Existing = Record;
    type Content = ();
    type Listed = Vec<DnsRecord>;

    fn resource(record: &Record) -> Resource {
        dns::resource(record)
    }

    async fn list(
        zone: &Zone,
        configured: &[Record],
    ) -> Result<(Vec<Found<Record>>, Vec<DnsRecord>)> {
        dns::within(&zone.name, configured)?;
        let records = zone.client.records(&zone.id().await?).await?;
        let found = records.iter().filter_map(|record| {
            Some(Found {
                thing: dns::read(record)?,
                owned: dns::owned(record, &zone.locket),
            })
        });
        let found = found.collect();
        Ok((found, records))
    }

    async fn create(zone: &Zone, _: &Vec<DnsRecord>, record: &Record, (): ()) -> Result<()> {
        let write = dns::write(record, &infrastructure::owner(&zone.locket))?;
        zone.client.create_record(&zone.id().await?, &write).await
    }

    async fn update(
        zone: &Zone,
        records: &Vec<DnsRecord>,
        from: &Record,
        to: &Record,
    ) -> Result<()> {
        let id = zone.id_of(records, from);
        let write = dns::write(to, &infrastructure::owner(&zone.locket))?;
        let zone_id = zone.id().await?;
        zone.client.change_record(&zone_id, &id, &write).await
    }

    async fn delete(zone: &Zone, records: &Vec<DnsRecord>, record: &Record) -> Result<()> {
        let id = zone.id_of(records, record);
        zone.client.delete_record(&zone.id().await?, &id).await
    }
}

/// Returns each thing of `configured` as it exists in a zone whose settings are `settings` and
/// whose bot management is `bot` if it was read. A thing the zone does not have is omitted, so a
/// plan creates it.
fn existing(
    configured: &[Thing<Kind>],
    settings: &[Setting],
    bot: Option<&Value>,
) -> Vec<Found<Thing<Kind>>> {
    let existing = configured.iter().filter_map(|thing| {
        let state = match thing.kind {
            Kind::Setting => (settings.iter())
                .find(|setting| setting.id == thing.name)
                .map(|setting| setting.value.clone().unwrap_or(Value::Null)),
            Kind::BotManagement => bot.cloned(),
        };
        Some(Found::owned(Thing {
            kind: thing.kind,
            name: thing.name.clone(),
            state: state?,
        }))
    });
    existing.collect()
}

/// The things a zone's settings configure: each setting and the bot management. Each exists as
/// long as the zone does, is read only if configured, and is never deleted. A thing the zone's
/// list does not contain is planned as a create, which sets it.
#[derive(Debug, Clone, Copy)]
pub(crate) struct Things;

impl infrastructure::Kind for Things {
    type Account = Zone;
    type Configured = Thing<Kind>;
    type Existing = Thing<Kind>;
    type Content = ();
    type Listed = ();

    fn resource(thing: &Thing<Kind>) -> Resource {
        thing.resource()
    }

    fn as_configured(found: &Thing<Kind>, configured: &Thing<Kind>) -> Thing<Kind> {
        found.as_configured(configured)
    }

    async fn list(
        zone: &Zone,
        configured: &[Thing<Kind>],
    ) -> Result<(Vec<Found<Thing<Kind>>>, ())> {
        let id = zone.id().await?;
        let settings = zone.settings(&id, configured).await?;
        let bot = if configured
            .iter()
            .any(|thing| thing.kind == Kind::BotManagement)
        {
            Some(account::bot_management(
                zone.client.bot_management(&id).await?,
            ))
        } else {
            None
        };
        Ok((existing(configured, &settings, bot.as_ref()), ()))
    }

    async fn create(zone: &Zone, (): &(), thing: &Thing<Kind>, (): ()) -> Result<()> {
        zone.set(None, thing).await
    }

    async fn update(zone: &Zone, (): &(), from: &Thing<Kind>, to: &Thing<Kind>) -> Result<()> {
        zone.set(Some(from), to).await
    }

    async fn delete(_: &Zone, (): &(), thing: &Thing<Kind>) -> Result<()> {
        let undeletable = Error::Undeletable {
            kind: thing.kind,
            name: thing.name.clone(),
        };
        Err(undeletable.into())
    }
}

#[cfg(test)]
mod tests {
    use infrastructure::Kind as _;
    use infrastructure::account::Thing;
    use locket::schema::test;
    use serde_json::json;

    use super::{Things, Zone, existing};
    use crate::account::Kind;
    use crate::error::Error;
    use crate::wire::Setting;

    /// Returns the zone `example.org` of the canonical locket.
    fn zone() -> Zone {
        let locket = test::root(0).child(&test::LOCKET).id();
        Zone::new("token".to_owned(), "example.org", locket)
    }

    /// Returns the setting `id` with the value `value`.
    fn setting(id: &str, value: serde_json::Value) -> Thing<Kind> {
        Thing {
            kind: Kind::Setting,
            name: id.to_owned(),
            state: value,
        }
    }

    #[test]
    fn a_setting_the_zone_does_not_have_is_not_listed() {
        let configured = [
            setting("ssl", json!("strict")),
            setting("always_use_tls", json!("on")),
        ];
        let settings = [Setting {
            id: "ssl".to_owned(),
            value: Some(json!("full")),
        }];
        let found = existing(&configured, &settings, None);
        let names: Vec<&str> = found
            .iter()
            .map(|found| found.thing.name.as_str())
            .collect();
        assert_eq!(names, ["ssl"]);
    }

    #[tokio::test]
    async fn the_bot_management_is_never_deleted() {
        let thing = Thing {
            kind: Kind::BotManagement,
            name: "example.org".to_owned(),
            state: json!({ "fight_mode": true }),
        };
        let undeletable = Error::Undeletable {
            kind: Kind::BotManagement,
            name: "example.org".to_owned(),
        };
        let deleted = Things::delete(&zone(), &(), &thing).await;
        assert_eq!(deleted, Err(undeletable.into()));
    }
}
