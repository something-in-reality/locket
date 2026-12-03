//! A zone's DNS records.
//!
//! A record is keyed by its type and name, and by its content where the type holds several
//! records at one name; a CNAME is the one record of its name. A record's state is its content,
//! TTL, proxying, priority and the mark in its comment, normalised as it is parsed: a name in
//! Punycode, lower case, without a trailing dot, a host name or an address as it is compared,
//! and TXT content as its text whatever its quoting.

use std::fmt;
use std::net::Ipv6Addr;

use reqwest::Method;
use serde::Serialize;
use serde_json::{Value as Json, json};

use super::{Access, Declaration, Reason, differing, kept, unread};
use crate::engine::{Address, Context, Held, Known, Listing, Observed, Refused};
use crate::http::Call;
use crate::mark;

use super::super::dns::{
    CloudflareRecord, automatic_when_proxied, host, hostname, normal, overwrite, qualified, text,
};
use super::super::{CONTENT, Client, Record};
use super::Cloudflare;
use crate::plan::Fields;

/// The types of which a name holds one record.
const SINGLE: [&str; 1] = ["CNAME"];

/// A record of a zone.
#[derive(Debug)]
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
    /// Returns the key of a record of `type` at `name` holding `content`.
    pub(super) fn of(r#type: &str, name: &str, content: &str) -> Key {
        if SINGLE.contains(&r#type) {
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

    /// Returns the key of the record of `type` at `name`, whose content is not known.
    fn pending(r#type: &str, name: &str) -> Key {
        Key::One {
            r#type: r#type.to_owned(),
            name: name.to_owned(),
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
    fn stated(record: &Record, mark: &str) -> State {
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
            comment: Some(mark.to_owned()),
        }
    }

    /// Returns the fields as a write sends them: a null comment clears a held mark.
    fn fields(&self) -> Fields<Json> {
        Fields::from([
            (String::from(CONTENT), Json::from(self.content.clone())),
            (String::from("ttl"), Json::from(self.ttl)),
            (String::from("proxied"), Json::from(self.proxied)),
            (String::from("priority"), Json::from(self.priority)),
            (String::from("comment"), Json::from(self.comment.clone())),
        ])
    }
}

/// Records whose content waits on the object at `at`: they are
/// [`Known::After`] it until `read` returns them.
#[derive(Debug, Clone)]
pub struct Derived {
    /// The object the records' content is read from.
    pub at: Address,
    /// The type and name of each record it will be, as the plan names them while it waits.
    pub pending: Vec<(String, String)>,
    /// The mark of the records.
    pub mark: String,
    /// Returns the records as what the observed accounts hold gives them, none while that is not
    /// held.
    pub read: fn(&Observed) -> Result<Option<Vec<Record>>, Refused>,
}

/// Returns the key and state of `record`, marked `mark`, declared in the zone `zone`.
fn declared(zone: &str, record: &Record, mark: &str) -> Result<(Key, State), Declaration> {
    record
        .validate(zone)
        .map_err(|reason| Declaration::Record {
            zone: zone.to_owned(),
            reason: Reason(reason),
        })?;
    let state = State::stated(record, mark);
    let key = Key::of(
        &record.r#type.to_string(),
        &normal(&record.name),
        &state.content,
    );
    Ok((key, state))
}

/// Returns `held` as Cloudflare answers it, in the zone `zone`.
fn held_record(zone: &str, held: &CloudflareRecord) -> Held<Kind> {
    let state = State::held(held);
    Held {
        key: Key::of(&held.r#type, &qualified(zone, &held.name), &state.content),
        id: held.id.clone(),
        state,
    }
}

/// Returns the failure of a write after which Cloudflare holds `held` and not `sent`.
fn settled(sent: &State, held: Held<Kind>) -> Call<Held<Kind>> {
    kept(&differing(&held.state, sent))?;
    Ok(held)
}

impl crate::engine::Kind for Kind {
    type Provider = Cloudflare;
    type Key = Key;
    type State = State;

    const NAME: &'static str = "dns_record";

    fn desired(cx: &Context<'_, Cloudflare>) -> Result<Vec<(Key, Known<State>)>, Refused> {
        let Some(file) = cx.file.zone(cx.account).map_err(Refused::new)? else {
            return Ok(Vec::new());
        };
        let zone = cx.account;
        let mut desired = Vec::new();
        for marked in &file.required.records {
            let (key, state) =
                declared(zone, &marked.record, &marked.mark).map_err(Refused::new)?;
            desired.push((key, Known::Now(state)));
        }
        for derived in &file.required.derived {
            match (derived.read)(cx.observed)? {
                Some(records) => {
                    for record in &records {
                        let (key, state) =
                            declared(zone, record, &derived.mark).map_err(Refused::new)?;
                        desired.push((key, Known::Now(state)));
                    }
                }
                None => {
                    for (r#type, name) in &derived.pending {
                        let key = Key::pending(r#type, &normal(name));
                        desired.push((key, Known::After(derived.at.clone())));
                    }
                }
            }
        }
        Ok(desired)
    }

    async fn list(c: &Access) -> Call<Listing<Kind>> {
        let Some((client, _)) = c.zone() else {
            return Ok(Listing::default());
        };
        let id = client.zone_id().await?;
        let (records, unseen) = client.read_records(id).await?;
        Ok(Listing {
            held: records
                .iter()
                .map(|record| held_record(&client.zone, record))
                .collect(),
            notes: unread(unseen),
        })
    }

    /// Creates the record `key` as `desired`. A proxied record's TTL is automatic.
    async fn create(c: &Access, key: &Key, desired: &State) -> Call<Held<Kind>> {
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
        settled(desired, held_record(&client.zone, &created))
    }

    /// Overwrites `held` whole: read, `desired` laid over it, written back, so its comment and
    /// tags are kept.
    async fn update(c: &Access, held: &Held<Kind>, desired: &State) -> Call<Held<Kind>> {
        let (client, _) = zone(c)?;
        let zone = client.zone_id().await?;
        let path = format!("zones/{zone}/dns_records/{}", held.id);
        let (current, _, _): (Json, _, _) =
            Client::send(client.request(Method::GET, &path)).await?;
        let body = overwrite(current, &desired.fields())?;
        let request = client.request(Method::PUT, &path).json(&body);
        let (updated, _, _): (CloudflareRecord, _, _) = Client::send(request).await?;
        settled(desired, held_record(&client.zone, &updated))
    }

    async fn delete(c: &Access, held: &Held<Kind>) -> Call<()> {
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
