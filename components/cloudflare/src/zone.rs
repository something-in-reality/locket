//! A zone as an account: its settings and its bot management, as one request reaches them.

use std::cell::RefCell;

use locket::schema::provider::account::{Change, Outcome, Resource, Update};
use locket::schema::{Error, Result};
use provider::Account;
use provider::account::{as_stated, resource, state};
use serde_json::Value;

use crate::client::Client;
use crate::file::{self, BOT_MANAGEMENT, SETTING};
use crate::wire::Setting;

/// The zone, for one request: its client, its name, and its id, looked up once.
#[derive(Debug)]
pub(crate) struct Zone {
    client: Client,
    name: String,
    id: RefCell<Option<String>>,
}

impl Zone {
    /// Returns the zone `name` the API token `token` reaches.
    pub(crate) fn new(token: String, name: &str) -> Zone {
        Zone {
            client: Client::new(token),
            name: name.trim_end_matches('.').to_ascii_lowercase(),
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

    /// Returns the value of each setting of `stated` the zone holds: those its list holds, and
    /// each other read by its id.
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

    /// Returns `value`, which Cloudflare answered of the thing `thing`, as `thing` states it.
    fn made(thing: &Resource, value: &Value) -> Result<Outcome> {
        let value = as_stated(value, &state(thing)?);
        Ok(Outcome::Made(resource(&thing.kind, &thing.name, &value)))
    }
}

impl Account<Resource> for Zone {
    async fn plan(&self, stated: Vec<Resource>) -> Result<Vec<Change>> {
        let id = self.id().await?;
        let settings = self.settings(&id, &stated).await?;
        let bot = if stated.iter().any(|thing| thing.kind == BOT_MANAGEMENT) {
            Some(file::bot_management(self.client.bot_management(&id).await?))
        } else {
            None
        };
        let held = provider::account::held(&stated, |thing| match thing.kind.as_str() {
            SETTING => settings
                .iter()
                .find(|setting| setting.id == thing.name)
                .map(|setting| setting.value.clone().unwrap_or(Value::Null)),
            _ => bot.clone(),
        })?;
        Ok(provider::account::plan(stated, held))
    }

    async fn apply(&self, change: Change) -> Result<Outcome> {
        let (from, to) = match change {
            Change::Create(to) => (None, to),
            Change::Update(Update { from, to }) => (Some(from), to),
            Change::Delete(thing) => {
                return Err(Error::Reject(format!(
                    "{} `{}` exists with its zone and is not deleted",
                    thing.kind, thing.name
                )));
            }
        };
        let id = self.id().await?;
        let stated = state(&to)?;
        match to.kind.as_str() {
            SETTING => {
                let set = self.client.set_setting(&id, &to.name, &stated).await?;
                Zone::made(&to, &set.value.unwrap_or(Value::Null))
            }
            BOT_MANAGEMENT => {
                let held = file::bot_management(self.client.bot_management(&id).await?);
                let from = from.as_ref().map(state).transpose()?;
                let from = from.unwrap_or_else(|| Value::Object(serde_json::Map::new()));
                let fields = file::put(&held, &from, &stated);
                let put = self.client.put_bot_management(&id, &fields).await?;
                Zone::made(&to, &file::bot_management(put))
            }
            _ => Err(Error::Reject(format!(
                "zone `{}` holds no {} `{}`",
                self.name, to.kind, to.name
            ))),
        }
    }
}
