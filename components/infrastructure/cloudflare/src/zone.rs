//! A zone as an account, accessed for the duration of one request: its DNS records
//! ([`Records`]), and the settings and bot management configured by its settings ([`Things`]).

use std::cell::RefCell;

use infrastructure::account::{read, resource, state};
use infrastructure::{Held, Kind, Refused};
use locket::schema::Result;
use locket::schema::identity::{Id, Locket};
use locket::schema::provider::Resource;
use locket::schema::provider::dns::Record;
use serde_json::Value;

use crate::account::{self, BOT_MANAGEMENT, SETTING};
use crate::client::Client;
use crate::dns;
use crate::error::Error;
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
    ///
    /// # Errors
    ///
    /// [`Refused::Moved`] if the records read contain no record equal to `record` that the
    /// locket owns.
    fn take(&self, record: &Record) -> Result<String, Refused> {
        let mut records = self.records.borrow_mut();
        let found = records
            .iter()
            .position(|held| dns::is(held, record, &self.locket));
        let found = found.ok_or_else(|| Refused::Moved(dns::resource(record)))?;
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
            _ => return Err(absent(&self.name, to).into()),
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
        dns::within(&zone.name, stated)?;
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
        Ok(made(
            &zone.client.create_record(&zone.id().await?, &write).await?,
        )?)
    }

    async fn update(zone: &Zone, from: &Record, to: &Record) -> Result<Record> {
        let id = zone.take(from)?;
        let write = dns::write(to, &infrastructure::owner(&zone.locket))?;
        Ok(made(
            &zone
                .client
                .change_record(&zone.id().await?, &id, &write)
                .await?,
        )?)
    }

    async fn delete(zone: &Zone, record: &Record) -> Result<()> {
        let id = zone.take(record)?;
        zone.client.delete_record(&zone.id().await?, &id).await
    }
}

/// Returns the record that Cloudflare's response reports as stored.
///
/// # Errors
///
/// [`Error::Unread`] if the record does not read as data of its type.
fn made(record: &DnsRecord) -> Result<Record, Error> {
    dns::held(record).ok_or_else(|| Error::Unread {
        name: record.name.clone(),
    })
}

/// Returns each thing of `stated` as it exists in a zone whose settings are `settings` and whose
/// bot management is `bot` if it was read. A thing the zone does not have is omitted, so a plan
/// creates it.
fn existing(stated: &[Resource], settings: &[Setting], bot: Option<&Value>) -> Vec<Held<Resource>> {
    let existing = stated.iter().filter_map(|thing| {
        let value = match thing.kind.as_str() {
            SETTING => (settings.iter())
                .find(|setting| setting.id == thing.name)
                .map(|setting| setting.value.clone().unwrap_or(Value::Null)),
            BOT_MANAGEMENT => bot.cloned(),
            _ => None,
        };
        Some(Held::owned(resource(&thing.kind, &thing.name, &value?)))
    });
    existing.collect()
}

/// Returns the error for `thing`, which the zone `zone` does not have.
fn absent(zone: &str, thing: &Resource) -> Error {
    Error::Absent {
        zone: zone.to_owned(),
        kind: thing.kind.clone(),
        name: thing.name.clone(),
    }
}

/// The things a zone's settings configure: each setting and the bot management. Each exists as
/// long as the zone does, is read only if configured, and is never created or deleted: a plan
/// that configures a setting the zone does not have is refused.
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
        Ok(existing(stated, &settings, bot.as_ref()))
    }

    async fn create(zone: &Zone, thing: &Resource, (): ()) -> Result<Resource> {
        zone.set(None, thing).await
    }

    async fn update(zone: &Zone, from: &Resource, to: &Resource) -> Result<Resource> {
        zone.set(Some(from), to).await
    }

    async fn delete(_: &Zone, thing: &Resource) -> Result<()> {
        let undeletable = Error::Undeletable {
            kind: thing.kind.clone(),
            name: thing.name.clone(),
        };
        Err(undeletable.into())
    }
}

#[cfg(test)]
mod tests {
    use std::assert_matches;

    use infrastructure::account::resource;
    use infrastructure::{Kind as _, Refused};
    use locket::schema::provider::dns::{Kind, Record};
    use locket::schema::test;
    use serde_json::json;

    use super::{Things, Zone, existing, made};
    use crate::account::{BOT_MANAGEMENT, SETTING};
    use crate::dns;
    use crate::error::Error;
    use crate::wire::{DnsRecord, Setting};

    /// Returns the zone `example.org` of the canonical locket.
    fn zone() -> Zone {
        let locket = test::root(0).child(&test::LOCKET).id();
        Zone::new("token".to_owned(), "example.org", locket)
    }

    /// Returns the record of type `kind` named `name`, as Cloudflare stores it, with `content`
    /// and no comment.
    fn stored(kind: &str, name: &str, content: &str) -> DnsRecord {
        DnsRecord {
            id: "023e105f4ecef8ad9ca31a8372d0c353".to_owned(),
            kind: kind.to_owned(),
            name: name.to_owned(),
            content: content.to_owned(),
            priority: None,
            data: None,
            comment: None,
        }
    }

    #[test]
    fn a_change_to_a_record_the_locket_does_not_own_is_refused_as_moved() {
        let zone = zone();
        let record = Record {
            name: "example.org".to_owned(),
            kind: Kind::A,
            value: "192.0.2.1".to_owned(),
        };
        *zone.records.borrow_mut() = vec![stored("A", "example.org", "192.0.2.1")];
        assert_matches!(
            zone.take(&record),
            Err(Refused::Moved(moved)) if moved == dns::resource(&record)
        );
    }

    #[test]
    fn a_stored_record_that_does_not_read_as_its_type_is_refused() {
        let srv = stored("SRV", "_sip._tcp.example.org", "");
        assert_matches!(
            made(&srv),
            Err(Error::Unread { name }) if name == "_sip._tcp.example.org"
        );
    }

    #[test]
    fn a_setting_the_zone_does_not_have_is_not_held() {
        let stated = [
            resource(SETTING, "ssl", &json!("strict")),
            resource(SETTING, "always_use_tls", &json!("on")),
        ];
        let settings = [Setting {
            id: "ssl".to_owned(),
            value: Some(json!("full")),
        }];
        let held = existing(&stated, &settings, None);
        let names: Vec<&str> = held.iter().map(|held| held.thing.name.as_str()).collect();
        assert_eq!(names, ["ssl"]);
    }

    #[tokio::test]
    async fn the_bot_management_is_never_deleted() {
        let thing = resource(
            BOT_MANAGEMENT,
            "example.org",
            &json!({ "fight_mode": true }),
        );
        let undeletable = Error::Undeletable {
            kind: BOT_MANAGEMENT.to_owned(),
            name: "example.org".to_owned(),
        };
        let deleted = Things::delete(&zone(), &thing).await;
        assert_eq!(deleted, Err(undeletable.into()));
    }
}
