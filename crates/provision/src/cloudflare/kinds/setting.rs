//! A zone's settings.
//!
//! A setting exists with its zone and is never deleted: a declared setting is set with its typed
//! value, and one the file does not state is not read. A setting the zone's list leaves out is
//! read by its id.

use reqwest::Method;
use serde::Serialize;
use serde_json::{Value as Json, json};

use super::super::Client;
use super::super::zone::{CloudflareSetting, agrees};
use super::{Access, Cloudflare, kept, unread};
use crate::engine::{Context, Held, Known, Listing, Refused, Undeclared};
use crate::http::{Call, Failure};

/// A setting of a zone.
#[derive(Debug)]
pub struct Kind;

/// A setting's value.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct State {
    /// The value; null where the zone holds none.
    pub value: Json,
}

/// Returns `setting`, held in the zone `zone`.
fn held_setting(zone: &str, setting: CloudflareSetting) -> Held<Kind> {
    Held {
        id: format!("{zone}/{}", setting.id),
        key: setting.id,
        state: State {
            value: setting.value.unwrap_or(Json::Null),
        },
    }
}

/// Sets the setting `key` to `desired` and returns it as Cloudflare answers it.
async fn set(c: &Access, key: &str, desired: &State) -> Call<Held<Kind>> {
    let (client, _) = c
        .zone()
        .ok_or_else(|| Failure::Refused(String::from("a Cloudflare account holds no setting")))?;
    let zone = client.zone_id().await?;
    let path = format!("zones/{zone}/settings/{key}");
    let request = client
        .request(Method::PATCH, &path)
        .json(&json!({ "value": desired.value }));
    let (updated, _, _): (CloudflareSetting, _, _) = Client::send(request).await?;
    let held = held_setting(&client.zone, updated);
    if !agrees(&held.state.value, &desired.value) {
        kept(&[String::from("value")])?;
    }
    Ok(held)
}

impl crate::engine::Kind for Kind {
    type Provider = Cloudflare;
    type Key = String;
    type State = State;

    const NAME: &'static str = "setting";
    const UNDECLARED: Undeclared<State> = Undeclared::Keep;

    /// A declared setting whose held value agrees with it, as [`agrees`] compares them, is
    /// stated as the held value.
    fn desired(cx: &Context<'_, Cloudflare>) -> Result<Vec<(String, Known<State>)>, Refused> {
        let Some(file) = cx.file.zone(cx.account).map_err(Refused::new)? else {
            return Ok(Vec::new());
        };
        Ok(file
            .settings
            .iter()
            .map(|(id, declared)| {
                let state = match cx.observed.get::<Kind>(cx.account, id) {
                    Some(held) if agrees(&held.state.value, declared) => held.state.clone(),
                    _ => State {
                        value: declared.clone(),
                    },
                };
                (id.clone(), Known::Now(state))
            })
            .collect())
    }

    /// Lists the settings the zone's file states.
    async fn list(c: &Access) -> Call<Listing<Kind>> {
        let Some((client, scope)) = c.zone() else {
            return Ok(Listing::default());
        };
        if scope.settings.is_empty() {
            return Ok(Listing::default());
        }
        let id = client.zone_id().await?;
        let declared: Vec<&str> = scope.settings.iter().map(String::as_str).collect();
        let read = client.read_settings(id, &declared).await?;
        if let Some((setting, failure)) = read.failed.into_iter().next() {
            return Err(failure.context(&setting));
        }
        Ok(Listing {
            held: read
                .found
                .into_iter()
                .filter(|setting| scope.settings.contains(&setting.id))
                .map(|setting| held_setting(&client.zone, setting))
                .collect(),
            notes: unread(read.unseen),
        })
    }

    async fn create(c: &Access, key: &String, desired: &State) -> Call<Held<Kind>> {
        set(c, key, desired).await
    }

    async fn update(c: &Access, held: &Held<Kind>, desired: &State) -> Call<Held<Kind>> {
        set(c, &held.key, desired).await
    }

    /// A setting exists with its zone: a deletion is refused, which [`Undeclared::Keep`] never
    /// asks for.
    async fn delete(_: &Access, _: &Held<Kind>) -> Call<()> {
        Err(Failure::Refused(String::from(
            "a setting exists with its zone",
        )))
    }
}
