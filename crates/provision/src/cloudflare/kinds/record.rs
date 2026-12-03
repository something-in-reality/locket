//! A zone's DNS records.
//!
//! A record is keyed by its type and name where the declaration states one record of its type at
//! its name, and so a CNAME always, and otherwise by its type, name and content: a changed
//! content of the one record is an update of it. The records the declaration requires are
//! [`required`](super::required)'s. A record's state is its content,
//! TTL, proxying, priority and the mark in its comment, normalised as it is parsed: a name in
//! Punycode, lower case, without a trailing dot, a host name or an address as it is compared,
//! and TXT content as its text whatever its quoting.

use std::fmt;
use std::net::Ipv6Addr;

use reqwest::Method;
use serde::Serialize;
use serde_json::{Value as Json, json};

use std::collections::BTreeMap;

use super::Access;
use super::required::{required, unsent};
use crate::engine::{Context, Held, Known, Listing, Refused};
use crate::http::Call;
use crate::mark;

use super::super::dns::{
    CloudflareRecord, Fields, automatic_when_proxied, host, hostname, overwrite, qualified, text,
};
use super::super::{CONTENT, Client, Record};
use super::Cloudflare;

/// A record of a zone.
#[derive(Debug, Clone, Copy)]
pub struct Kind;

/// What tells a record from its siblings.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub enum Key {
    /// The one record of its type at its name, whatever its content.
    One {
        /// The type, as `CNAME`.
        r#type: String,
        /// The name, in full, in Punycode, lower case, without a trailing dot.
        name: String,
    },
    /// The record of its type, name and content.
    Each {
        /// The type, as `TXT`.
        r#type: String,
        /// The name.
        name: String,
        /// The content, as [`content`] normalises it.
        content: String,
    },
}

impl Key {
    /// Returns the key of a record of `type` at `name` holding `content`, the one record of its
    /// type at its name where `one` holds.
    fn of(r#type: &str, name: &str, content: &str, one: bool) -> Key {
        if one {
            Key::One {
                r#type: r#type.to_owned(),
                name: name.to_owned(),
            }
        } else {
            Key::Each {
                r#type: r#type.to_owned(),
                name: name.to_owned(),
                content: content.to_owned(),
            }
        }
    }

    fn name(&self) -> &str {
        match self {
            Key::One { name, .. } | Key::Each { name, .. } => name,
        }
    }

    fn r#type(&self) -> &str {
        match self {
            Key::One { r#type, .. } | Key::Each { r#type, .. } => r#type,
        }
    }
}

impl fmt::Display for Key {
    /// Writes `<type>/<name>`, then ` <content>` where the key holds it.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}/{}", self.r#type(), self.name())?;
        if let Key::Each { content, .. } = self {
            write!(f, " {content}")?;
        }
        Ok(())
    }
}

/// A record's fields.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct State {
    /// The content, as [`content`] normalises it.
    pub content: String,
    /// The time to live in seconds; 1 is Cloudflare's automatic.
    pub ttl: u32,
    /// Whether Cloudflare proxies the name.
    pub proxied: bool,
    /// A mail exchanger's priority.
    pub priority: Option<u16>,
    /// The mark, `None` where the comment is none or is not a mark.
    pub comment: Option<String>,
}

/// Returns `raw`, the content of a record of `type`, as records are compared: a host name in
/// Punycode, lower case, without a trailing dot; a TXT record as its text; an AAAA record as
/// its address in canonical notation; any other content as written.
#[must_use]
pub fn content(r#type: &str, raw: &str) -> String {
    match r#type {
        r#type if hostname(r#type) => host(raw),
        "TXT" => text(raw),
        "AAAA" => raw
            .parse::<Ipv6Addr>()
            .map_or_else(|_| raw.to_owned(), |address| address.to_string()),
        _ => raw.to_owned(),
    }
}

impl State {
    /// Returns the fields of the record `held` as Cloudflare holds it.
    fn held(held: &CloudflareRecord) -> State {
        State {
            content: content(&held.r#type, &held.content),
            ttl: held.ttl.unwrap_or(1),
            proxied: held.proxied.unwrap_or(false),
            priority: held.priority,
            comment: held
                .comment
                .clone()
                .filter(|comment| mark::marked(comment).is_some()),
        }
    }

    /// Returns the fields of the record `record`, marked `mark`.
    pub(super) fn stated(record: &Record, mark: Option<String>) -> State {
        State {
            content: content(&record.r#type.to_string(), &record.content),
            ttl: record
                .ttl
                .and_then(|ttl| u32::try_from(ttl).ok())
                .unwrap_or(1),
            proxied: record.proxied.unwrap_or(false),
            priority: record
                .priority
                .and_then(|priority| u16::try_from(priority).ok()),
            comment: mark,
        }
    }

    /// Returns the fields as a write sends them: a null comment clears a held mark.
    fn fields(&self) -> Fields {
        Fields::from([
            (String::from(CONTENT), Json::from(self.content.clone())),
            (String::from("ttl"), Json::from(self.ttl)),
            (String::from("proxied"), Json::from(self.proxied)),
            (String::from("priority"), Json::from(self.priority)),
            (String::from("comment"), Json::from(self.comment.clone())),
        ])
    }
}

/// Returns `held` as Cloudflare answers it, in the zone `zone`, the one record of its type at its
/// name where `one` holds.
fn held_record(zone: &str, held: &CloudflareRecord, one: bool) -> Held<Kind> {
    let state = State::held(held);
    let name = qualified(zone, &held.name);
    Held {
        key: Key::of(&held.r#type, &name, &state.content, one),
        id: held.id.clone(),
        state,
    }
}

/// Returns whether `a` and `b` are records of one type at one name.
fn sited(a: &Key, b: &Key) -> bool {
    a.r#type() == b.r#type() && a.name() == b.name()
}

impl crate::engine::Kind for Kind {
    type Provider = Cloudflare;
    type Key = Key;
    type State = State;

    const NAME: &'static str = "dns_record";

    /// The records [`required`] of the zone, each the one of its type at its name where the
    /// zone requires one, or it is a CNAME.
    fn desired(cx: &Context<'_, Cloudflare>) -> Result<Vec<(Key, Known<State>)>, Refused> {
        if cx.file.zone(cx.account).map_err(Refused::new)?.is_none() {
            return Ok(Vec::new());
        }
        let required: Vec<_> = required(cx)
            .map_err(Refused::new)?
            .into_iter()
            .filter(|claim| claim.zone == cx.account)
            .collect();
        let mut sites: BTreeMap<(&str, &str), usize> = BTreeMap::new();
        for claim in &required {
            *sites.entry((&claim.r#type, &claim.name)).or_default() += 1;
        }
        Ok(required
            .iter()
            .map(|claim| {
                let one = claim.r#type == "CNAME" || sites[&(&*claim.r#type, &*claim.name)] == 1;
                let content = match &claim.state {
                    Known::Now(state) => state.content.as_str(),
                    Known::After(_) => "",
                };
                let key = Key::of(&claim.r#type, &claim.name, content, one);
                (key, claim.state.clone())
            })
            .collect())
    }

    fn notes(cx: &Context<'_, Cloudflare>) -> Vec<String> {
        match required(cx) {
            Ok(required) if matches!(cx.file.zone(cx.account), Ok(Some(_))) => {
                unsent(cx, &required)
            }
            _ => Vec::new(),
        }
    }

    /// Lists the records the zone's client reads. Of the records of a type at a name the zone
    /// declares one of, the one holding the declared content, or else the first, is keyed as
    /// that one; any other by its content.
    async fn list(
        c: &crate::engine::Client<'_, Self>,
        declared: &[(Key, Known<State>)],
    ) -> Call<Listing<Kind>> {
        let Some((client, _)) = c.zone() else {
            return Ok(Listing::default());
        };
        let id = client.zone_id().await?;
        let (records, unseen) = client.read_records(id).await?;
        let mut held: Vec<Held<Kind>> = records
            .iter()
            .map(|record| held_record(&client.zone, record, false))
            .collect();
        for (key, known) in declared {
            let Key::One { .. } = key else {
                continue;
            };
            let at = |held: &Held<Kind>| sited(&held.key, key);
            let content = match known {
                Known::Now(state) => Some(&state.content),
                Known::After(_) => None,
            };
            let one = (held
                .iter()
                .position(|held| at(held) && Some(&held.state.content) == content))
            .or_else(|| held.iter().position(at));
            if let Some(one) = one {
                held[one].key = key.clone();
            }
        }
        Ok(Listing {
            held,
            notes: crate::http::unread(unseen),
            failed: Vec::new(),
        })
    }

    /// Creates the record `key` as `desired`. A proxied record's TTL is automatic.
    async fn create(
        c: &crate::engine::Client<'_, Self>,
        key: &Key,
        desired: &State,
    ) -> Call<Held<Kind>> {
        let (client, _) = zone(c)?;
        let id = client.zone_id().await?;
        let mut body = json!({ "type": key.r#type(), "name": key.name() });
        for (field, value) in desired
            .fields()
            .iter()
            .filter(|(_, value)| !value.is_null())
        {
            body[field.as_str()] = value.clone();
        }
        automatic_when_proxied(&mut body);
        let request = client.request(Method::POST, &format!("zones/{id}/dns_records"));
        let (created, _, _): (CloudflareRecord, _, _) = Client::send(request.json(&body)).await?;
        Ok(held_record(
            &client.zone,
            &created,
            matches!(key, Key::One { .. }),
        ))
    }

    /// Overwrites `held` whole: read, `desired` laid over it, written back, so its comment and
    /// tags are kept.
    async fn update(
        c: &crate::engine::Client<'_, Self>,
        held: &Held<Kind>,
        desired: &State,
    ) -> Call<Held<Kind>> {
        let (client, _) = zone(c)?;
        let zone = client.zone_id().await?;
        let path = format!("zones/{zone}/dns_records/{}", held.id);
        let (current, _, _): (Json, _, _) =
            Client::send(client.request(Method::GET, &path)).await?;
        let body = overwrite(current, &desired.fields())?;
        let request = client.request(Method::PUT, &path).json(&body);
        let (updated, _, _): (CloudflareRecord, _, _) = Client::send(request).await?;
        let mut updated = held_record(&client.zone, &updated, false);
        updated.key = held.key.clone();
        Ok(updated)
    }

    async fn delete(c: &crate::engine::Client<'_, Self>, held: &Held<Kind>) -> Call<()> {
        let (client, _) = zone(c)?;
        let zone = client.zone_id().await?;
        let path = format!("zones/{zone}/dns_records/{}", held.id);
        let (_, _, _): (Json, _, _) = Client::send(client.request(Method::DELETE, &path)).await?;
        Ok(())
    }
}

/// Returns the zone's client, which a record of the Cloudflare account's file never needs.
fn zone(c: &Access) -> Call<(&Client, &super::Scope)> {
    c.zone().ok_or_else(|| {
        crate::http::Failure::Refused(String::from("a Cloudflare account holds no DNS record"))
    })
}
