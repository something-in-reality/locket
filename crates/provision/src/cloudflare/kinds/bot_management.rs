//! A zone's bot management.
//!
//! The bot management exists with its zone, keyed by the zone's name. Its state is the fields
//! the zone's plan holds. A declared field the zone does not hold agrees with any value, and one
//! whose held value agrees with it, as [`agrees`] compares them, is stated as the held value; an
//! object field changes by the declared members laid over the held ones. A change puts the
//! fields that change alone.

use std::collections::BTreeMap;

use reqwest::Method;
use serde_json::Value as Json;

use super::super::Client;
use super::super::zone::agrees;
use super::{Access, Cloudflare, kept, unread};
use crate::engine::{Context, Held, Known, Listing, Refused, Undeclared};
use crate::http::{Call, Failure};

/// The bot management of a zone.
#[derive(Debug)]
pub struct Kind;

/// The fields of the bot management, each as the zone holds it, without those held null.
pub type State = BTreeMap<String, Json>;

/// Returns the bot management of the zone `zone` held as `id`, answered as `fields`.
fn held_fields(zone: &str, id: &str, fields: State) -> Held<Kind> {
    Held {
        key: zone.to_owned(),
        id: id.to_owned(),
        state: fields
            .into_iter()
            .filter(|(_, value)| !value.is_null())
            .collect(),
    }
}

/// Returns `declared` laid over `held`: the declared members over the held ones of an object,
/// without the members held null.
fn laid_over(held: &Json, declared: &Json) -> Json {
    match (held, declared) {
        (Json::Object(held), Json::Object(declared)) => {
            let mut members = held.clone();
            members.retain(|_, member| !member.is_null());
            members.extend(declared.clone());
            Json::Object(members)
        }
        _ => declared.clone(),
    }
}

/// Puts `fields` to the zone's bot management and returns it as Cloudflare answers it.
async fn put(c: &Access, fields: &State, desired: &State) -> Call<Held<Kind>> {
    let (client, _) = c.zone().ok_or_else(|| {
        Failure::Refused(String::from("a Cloudflare account holds no bot management"))
    })?;
    let id = client.zone_id().await?;
    let request = client
        .request(Method::PUT, &format!("zones/{id}/bot_management"))
        .json(fields);
    let (updated, _, _): (State, _, _) = Client::send(request).await?;
    let held = held_fields(&client.zone, id, updated);
    let changed: Vec<String> = fields
        .iter()
        .filter(|(field, value)| {
            !held
                .state
                .get(*field)
                .is_some_and(|held| agrees(held, desired.get(*field).unwrap_or(value)))
        })
        .map(|(field, _)| field.clone())
        .collect();
    kept(&changed)?;
    Ok(held)
}

impl crate::engine::Kind for Kind {
    type Provider = Cloudflare;
    type Key = String;
    type State = State;

    const NAME: &'static str = "bot_management";
    const UNDECLARED: Undeclared<State> = Undeclared::Keep;

    fn desired(cx: &Context<'_, Cloudflare>) -> Result<Vec<(String, Known<State>)>, Refused> {
        let Some(file) = cx.file.zone(cx.account).map_err(Refused::new)? else {
            return Ok(Vec::new());
        };
        let Some(declared) = &file.bot_management else {
            return Ok(Vec::new());
        };
        let Json::Object(declared) = serde_json::to_value(declared).map_err(Refused::new)? else {
            return Ok(Vec::new());
        };
        let key = cx.account.to_owned();
        let mut state = match cx.observed.get::<Kind>(cx.account, &key) {
            Some(held) => held.state.clone(),
            None => State::new(),
        };
        let held = cx
            .observed
            .get::<Kind>(cx.account, &key)
            .map(|held| &held.state);
        for (field, value) in declared {
            match held {
                Some(held) => match held.get(&field) {
                    None => {}
                    Some(now) if agrees(now, &value) => {}
                    Some(now) => {
                        state.insert(field, laid_over(now, &value));
                    }
                },
                None => {
                    state.insert(field, value);
                }
            }
        }
        Ok(vec![(key, Known::Now(state))])
    }

    /// Lists the bot management when the zone's file states it.
    async fn list(c: &Access) -> Call<Listing<Kind>> {
        let Some((client, scope)) = c.zone() else {
            return Ok(Listing::default());
        };
        if !scope.bot_management {
            return Ok(Listing::default());
        }
        let id = client.zone_id().await?;
        let (fields, unseen) = client.read_bot_management(id).await?;
        Ok(Listing {
            held: vec![held_fields(&client.zone, id, fields)],
            notes: unread(unseen),
        })
    }

    async fn create(c: &Access, _: &String, desired: &State) -> Call<Held<Kind>> {
        put(c, desired, desired).await
    }

    async fn update(c: &Access, held: &Held<Kind>, desired: &State) -> Call<Held<Kind>> {
        let changed: State = desired
            .iter()
            .filter(|(field, value)| held.state.get(*field) != Some(*value))
            .map(|(field, value)| (field.clone(), value.clone()))
            .collect();
        put(c, &changed, desired).await
    }

    /// The bot management exists with its zone: a deletion is refused, which
    /// [`Undeclared::Keep`] never asks for.
    async fn delete(_: &Access, _: &Held<Kind>) -> Call<()> {
        Err(Failure::Refused(String::from(
            "bot management exists with its zone",
        )))
    }
}
